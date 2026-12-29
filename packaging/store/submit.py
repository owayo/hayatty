"""Submit an MSIX and the listing text to Microsoft Store as an update.

The submission API has no partial updates: a PUT replaces the whole submission. This
script edits the copy that the Store makes of the published submission and sends the
rest back unchanged. It never changes or deletes a submission that it did not create.
"""

import argparse
import http.client
import io
import json
import os
import re
import sys
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path
from xml.etree import ElementTree

LOGIN = "https://login.microsoftonline.com"
RESOURCE = "https://manage.devcenter.microsoft.com"
SERVICE = RESOURCE
LISTINGS = Path(__file__).with_name("listings.toml")
TEXT_FIELDS = {"shortDescription", "description", "features", "releaseNotes"}
MANIFEST = "{http://schemas.microsoft.com/appx/manifest/foundation/windows10}"
# The Store has taken over once it reports one of these. Certification can take days.
ACCEPTED = (
    "PreProcessing",
    "Certification",
    "Release",
    "PendingPublication",
    "Publishing",
    "Published",
)
POLL_SECONDS = 30
COMMIT_SECONDS = 30 * 60
UNCOMMITTED_SECONDS = 2 * 60


# Values that must not reach the public log, even inside an answer from the Store.
hidden = set()


class StoreError(Exception):
    """A refusal or failure to report."""


def hide(text):
    for value in filter(None, hidden):
        text = text.replace(value, "***")
    return text


def log(text):
    print(hide(str(text)), flush=True)


def reason(error):
    """Return the code and first line of the message from either service."""
    try:
        body = json.loads(error.read())
        code = body.get("code") or body.get("error") or ""
        message = body.get("message") or body.get("error_description") or ""
    except (AttributeError, OSError, ValueError):
        return ""
    return " ".join([str(code), *str(message).splitlines()[:1]])


def request(method, url, data=None, headers=None):
    """Return the decoded answer. Errors leave out the URL, which can be signed."""
    call = urllib.request.Request(url, data=data, headers=headers or {}, method=method)
    try:
        with urllib.request.urlopen(call, timeout=120) as response:
            body = response.read()
        return json.loads(body) if body.strip() else {}
    except urllib.error.HTTPError as error:
        raise StoreError(f"HTTP {error.code} {reason(error)}".strip()) from None
    except (OSError, ValueError, http.client.HTTPException) as error:
        raise StoreError(f"no usable answer ({type(error).__name__})") from None


def sign_in():
    names = (
        "AZURE_AD_TENANT_ID",
        "AZURE_AD_APPLICATION_CLIENT_ID",
        "AZURE_AD_APPLICATION_SECRET",
    )
    if missing := [name for name in names if not os.environ.get(name)]:
        raise StoreError(f"Set {', '.join(missing)}")
    tenant, client, secret = (os.environ[name] for name in names)
    hidden.add(secret)
    form = {
        "grant_type": "client_credentials",
        "client_id": client,
        "client_secret": secret,
        "resource": RESOURCE,
    }
    url = f"{LOGIN}/{urllib.parse.quote(tenant, safe='')}/oauth2/token"
    try:
        answer = request("POST", url, urllib.parse.urlencode(form).encode())
        token = answer["access_token"]
    except (KeyError, StoreError) as error:
        raise StoreError(f"Could not sign in: {error}") from None
    hidden.add(token)
    return token


class Product:
    def __init__(self, store_id, token):
        self.store_id = store_id
        self.headers = {
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
        }

    def call(self, method, path="", body=None):
        url = f"{SERVICE}/v1.0/my/applications/{self.store_id}{path}"
        data = None if body is None else json.dumps(body).encode()
        if method == "POST":
            data = data or b""  # Send Content-Length: 0 instead of leaving it out.
        try:
            return request(method, url, data, self.headers)
        except StoreError as error:
            raise StoreError(f"{method} {path or '/'} failed: {error}") from None

    def status(self, submission):
        return self.call("GET", f"/submissions/{submission}/status")

    def page(self, submission=None):
        products = "https://partner.microsoft.com/dashboard/products"
        app = f"{products}/{self.store_id}"
        return f"{app}/submissions/{submission}" if submission else app


def read_identity(package):
    with zipfile.ZipFile(package) as msix:
        manifest = ElementTree.fromstring(msix.read("AppxManifest.xml"))
    return manifest.find(f"{MANIFEST}Identity").attrib


def read_listings(version):
    with LISTINGS.open("rb") as file:
        listings = tomllib.load(file)
    for language, text in listings.items():
        if set(text) != TEXT_FIELDS:
            fields = ", ".join(sorted(TEXT_FIELDS))
            raise StoreError(f"{LISTINGS.name} must set {fields} for {language}")
        text["releaseNotes"] = text["releaseNotes"].replace("{version}", version)
        for field in TEXT_FIELDS - {"features"}:
            text[field] = text[field].strip()
    return listings


def numbers(version):
    if not re.fullmatch(r"\d+(\.\d+){3}", str(version)):
        raise StoreError(f"Unexpected package version {version!r}")
    return [int(part) for part in version.split(".")]


def kept(submission):
    """Return the prices and images, which an update must leave as they were."""
    pricing = submission["pricing"]
    images = {
        language.lower(): sorted(
            str(image.get("imageType"))
            for image in listing["baseListing"].get("images") or []
        )
        for language, listing in submission["listings"].items()
    }
    return pricing["priceId"], pricing.get("marketSpecificPricings") or {}, images


def revise(submission, package, identity, listings):
    """Replace the package and listing text. Refuse what this script does not expect."""
    by_hand = "Submit this version in Partner Center"
    pricing = submission.get("pricing") or {}
    markets = (pricing.get("marketSpecificPricings") or {}).values()
    prices = {pricing.get("priceId")} | set(markets) - {"Base", "NotAvailable"}
    if prices != {"Free"}:
        # The API rejects Base as the main price, and an empty one quietly makes a paid
        # app free. Never guess a price.
        raise StoreError(
            f"Expected a free app but found the prices {prices}. {by_hand}"
        )
    packages = submission["applicationPackages"]
    kinds = [str(old.get("architecture")).lower() for old in packages]
    if kinds != [identity["ProcessorArchitecture"]]:
        raise StoreError(f"Expected one x64 package but found {kinds}. {by_hand}")
    old = packages[0]
    if numbers(old.get("version")) >= numbers(identity["Version"]):
        raise StoreError(f"The Store already has version {old['version']}")
    old["fileStatus"] = "PendingDelete"
    packages.append(
        {
            "fileName": package.name,
            "fileStatus": "PendingUpload",
            "minimumDirectXVersion": "None",
            "minimumSystemRam": "None",
        }
    )
    for language, listing in submission["listings"].items():
        listing["baseListing"].update(listings.get(language.lower(), {}))


def upload(url, package):
    archive = io.BytesIO()
    with zipfile.ZipFile(archive, "w") as bundle:
        bundle.write(package, package.name)
    try:
        request("PUT", url, archive.getvalue(), {"x-ms-blob-type": "BlockBlob"})
    except StoreError as error:
        raise StoreError(f"Could not upload the package: {error}") from None


def create_draft(product):
    """A lost reply cannot prove ownership of a draft. Only read the app again."""
    try:
        draft = product.call("POST", "/submissions")
        if not isinstance(draft, dict) or not draft.get("id"):
            raise StoreError("POST /submissions returned no submission ID")
        return draft
    except StoreError as error:
        try:
            app = product.call("GET")
        except StoreError:
            app = {}
        pending = app.get("pendingApplicationSubmission") or {}
        submission = pending.get("id")
        target = f"submission {submission}" if submission else "for a draft"
        raise StoreError(
            f"{error}. A draft may have been created. "
            f"Check {target} in Partner Center before retrying: {product.page(submission)}"
        ) from None


def discard(product, submission):
    """Delete the draft that this run created. Left alone, it blocks the next run."""
    try:
        if product.status(submission).get("status") == "PendingCommit":
            product.call("DELETE", f"/submissions/{submission}")
            log(f"Deleted the unfinished draft {submission}.")
            return
    except StoreError as error:
        log(error)
    log(f"::warning::Check the unfinished draft: {product.page(submission)}")


def commit(product, submission):
    """Hand over the draft and return its status after the Store checks the files."""
    # The Store can act on a commit even when its answer never arrives. From here on,
    # only read the status. Never delete the submission or send the commit again.
    started = time.monotonic()
    try:
        product.call("POST", f"/submissions/{submission}/commit")
    except StoreError as error:
        log(f"::warning::{error}. Reading the status of {submission} instead.")
    status, details = "unknown", {}
    while (waited := time.monotonic() - started) < COMMIT_SECONDS:
        try:
            answer = product.status(submission)
        except StoreError as error:
            log(error)
        else:
            status = answer.get("status")
            details = answer.get("statusDetails") or {}
            log(f"Submission {submission}: {status}")
            if status in ACCEPTED:
                return status
            if status == "PendingCommit" and waited < UNCOMMITTED_SECONDS:
                pass  # The commit may still be on its way.
            elif status != "CommitStarted":
                break
        time.sleep(POLL_SECONDS)
    for problem in details.get("errors") or []:
        log(f"::error::{problem.get('code')}: {problem.get('details')}")
    raise StoreError(
        f"Submission {submission} stopped at {status}. "
        f"Check it before the next one: {product.page(submission)}"
    )


def submit(package, version, store_id):
    identity = read_identity(package)
    if identity["Version"] != f"{version}.0":
        raise StoreError(f"The MSIX has version {identity['Version']}, not {version}.0")
    listings = read_listings(version)
    product = Product(store_id, sign_in())
    app = product.call("GET")
    for field, name in (
        ("packageIdentityName", "Name"),
        ("publisherName", "Publisher"),
    ):
        if app.get(field) != identity[name]:
            raise StoreError(f"The {name} in the MSIX does not belong to {store_id}")
    if pending := app.get("pendingApplicationSubmission"):
        status = product.status(pending["id"]).get("status")
        advice = "Submit or delete that draft" if status == "PendingCommit" else "Wait"
        raise StoreError(
            f"Submission {pending['id']} is still at {status}, so nothing was sent. "
            f"{advice}, then rerun this job: {product.page(pending['id'])}"
        )
    published = app.get("lastPublishedApplicationSubmission")
    if not published:
        raise StoreError("Publish the first version in Partner Center")

    # The draft starts as a copy of this one. Refuse it here, before there is a draft.
    current = product.call("GET", f"/submissions/{published['id']}")
    revise(current, package, identity, listings)
    expected = kept(current)
    stored = {language.lower() for language in current["listings"]}
    for language in sorted(stored - listings.keys()):
        log(f"::warning::{LISTINGS.name} has no text for the {language} listing.")
    for language in sorted(listings.keys() - stored):
        log(f"::notice::Add the {language} listing in Partner Center to publish it.")

    draft = create_draft(product)
    submission = draft["id"]
    log(f"Created the draft {submission}.")
    try:
        # The storage service reads a bare plus sign in the signature as a space.
        address = draft["fileUploadUrl"].replace("+", "%2B")
        hidden.update(
            url.partition("?")[2] for url in (address, draft["fileUploadUrl"])
        )
        revise(draft, package, identity, listings)
        product.call("PUT", f"/submissions/{submission}", draft)
        # A PUT can succeed and still lose what it did not understand. Read it back.
        saved = product.call("GET", f"/submissions/{submission}")
        if not kept(draft) == kept(saved) == expected:
            raise StoreError("The draft lost a price, language or image")
        upload(address, package)
    except BaseException:
        discard(product, submission)
        raise
    status = commit(product, submission)
    if draft.get("targetPublishMode") == "Immediate":
        then = "It goes live after it passes"
    else:
        then = "After it passes, it follows the publishing option in Partner Center"
    return (
        f"Sent version {version} to certification as submission {submission} "
        f"({status}). {then}: {product.page(submission)}"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "package", type=Path, help="MSIX built for the reserved product"
    )
    parser.add_argument("--version", required=True, help="release version without a v")
    parser.add_argument("--product", required=True, help="Store ID of the app")
    args = parser.parse_args()
    try:
        message, failed = submit(args.package, args.version, args.product), False
    except StoreError as error:
        message, failed = hide(str(error)), True
    log(f"::error::{message}" if failed else message)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as file:
            file.write(f"### Microsoft Store\n\n{message}\n")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
