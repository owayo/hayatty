"""Check submit.py against a local stand-in for the services it calls."""

import contextlib
import copy
import http.server
import io
import json
import os
import tempfile
import threading
import unittest
import zipfile
from pathlib import Path
from unittest import mock

import submit

APP = "/v1.0/my/applications/9TEST"
SECRETS = {
    "AZURE_AD_TENANT_ID": "tenant",
    "AZURE_AD_APPLICATION_CLIENT_ID": "client",
    "AZURE_AD_APPLICATION_SECRET": "client-secret",
}
HIDDEN = ("client-secret", "access-token", "upload-signature")
PUBLISHED = {
    "id": "1",
    "pricing": {"priceId": "Free", "marketSpecificPricings": {}, "sales": []},
    "visibility": "Public",
    "targetPublishMode": "Immediate",
    "listings": {
        "ja-jp": {
            "baseListing": {
                "title": "Hayatty",
                "description": "古い説明",
                "keywords": ["端末"],
                "images": [{"id": "7", "fileName": "a.png", "fileStatus": "Uploaded"}],
            },
            "platformOverrides": {},
        }
    },
    "applicationPackages": [
        {
            "id": "3",
            "fileName": "hayatty-26.12.107-windows-x64.msix",
            "fileStatus": "Uploaded",
            "version": "26.12.107.0",
            "architecture": "X64",
        }
    ],
    "status": "Published",
}


class Store(http.server.ThreadingHTTPServer):
    """Keep one published submission and at most one draft, as the real service does."""

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.published = copy.deepcopy(PUBLISHED)
        self.app = {
            "packageIdentityName": "owayo.Hayatty",
            "publisherName": "CN=Test",
            "lastPublishedApplicationSubmission": {"id": "1"},
        }
        self.draft = self.upload = None
        self.calls = []
        self.refuse = {}  # (method, path) to the HTTP status to answer with
        self.drop = set()  # Paths that close the connection without an answer
        self.in_progress = "Certification"
        self.after_commit = ["CommitStarted", "PreProcessing"]
        self.save = lambda draft: draft  # Changes what the service keeps of a PUT
        self.errors = []

    def answer(self, method, path, body):
        if status := self.refuse.get((method, path)):
            # A real message could quote the request, so put every known secret in it.
            message = "refused client-secret"
            if path.startswith(APP):
                message += f" access-token {self.url}/upload?sig=upload-signature+1"
            return status, {"code": "InvalidParameterValue", "message": message}
        if path == "/tenant/oauth2/token":
            return 200, {"access_token": "access-token"}
        if path == "/upload":
            self.upload = body
            return 201, None
        if path == APP:
            return 200, self.app
        if path == f"{APP}/submissions/1":
            return 200, self.published
        if (method, path) == ("POST", f"{APP}/submissions"):
            self.draft = copy.deepcopy(self.published) | {
                "id": "2",
                "status": "PendingCommit",
                "fileUploadUrl": f"{self.url}/upload?sig=upload-signature+1",
            }
            self.app["pendingApplicationSubmission"] = {"id": "2"}
            return 201, self.draft
        if path == f"{APP}/submissions/2/status":
            status = self.draft["status"]
            if status != "PendingCommit" and len(self.after_commit) > 1:
                self.draft["status"] = self.after_commit.pop(1)
            return 200, {"status": status, "statusDetails": {"errors": self.errors}}
        if path == f"{APP}/submissions/8/status":
            return 200, {"status": self.in_progress}
        if (method, path) == ("PUT", f"{APP}/submissions/2"):
            self.draft = self.save(json.loads(body))
            return 200, self.draft
        if (method, path) == ("GET", f"{APP}/submissions/2"):
            return 200, self.draft
        if (method, path) == ("DELETE", f"{APP}/submissions/2"):
            self.draft = None
            del self.app["pendingApplicationSubmission"]
            return 204, None
        if (method, path) == ("POST", f"{APP}/submissions/2/commit"):
            self.draft["status"] = self.after_commit[0]
            return 202, {"status": "CommitStarted"}
        raise AssertionError(f"Unexpected request: {method} {path}")

    @property
    def url(self):
        return f"http://127.0.0.1:{self.server_port}"

    def count(self, method, path):
        return self.calls.count((method, APP + path))


class Handler(http.server.BaseHTTPRequestHandler):
    def handle_request(self):
        store = self.server
        path, _, query = self.path.partition("?")
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        store.calls.append((self.command, path))
        if path == "/upload":
            assert query == "sig=upload-signature%2B1", query
            assert self.headers["x-ms-blob-type"] == "BlockBlob"
        elif path.startswith(APP):
            assert self.headers["Authorization"] == "Bearer access-token"
        status, answer = store.answer(self.command, path, body)
        if path in store.drop:
            self.close_connection = True
            return
        data = b"" if answer is None else json.dumps(answer).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = do_POST = do_PUT = do_DELETE = handle_request

    def log_message(self, *_):
        pass


class SubmitTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.package = Path(folder.name, "hayatty-26.12.108-windows-x64.msix")
        self.summary = Path(folder.name, "summary.md")
        self.write_package()
        self.store = Store()
        thread = threading.Thread(target=self.store.serve_forever, args=(0.01,))
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(self.store.server_close)
        self.addCleanup(self.store.shutdown)
        environment = SECRETS | {"GITHUB_STEP_SUMMARY": str(self.summary)}
        for patch in (
            mock.patch.multiple(
                submit,
                LOGIN=self.store.url,
                SERVICE=self.store.url,
                POLL_SECONDS=0.01,
                COMMIT_SECONDS=0.5,
                UNCOMMITTED_SECONDS=0.05,
            ),
            mock.patch.dict(os.environ, environment),
        ):
            patch.start()
            self.addCleanup(patch.stop)

    def write_package(self, version="26.12.108.0", name="owayo.Hayatty"):
        with zipfile.ZipFile(self.package, "w") as msix:
            msix.writestr(
                "AppxManifest.xml",
                '<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/'
                f'windows10"><Identity Name="{name}" Publisher="CN=Test" '
                f'ProcessorArchitecture="x64" Version="{version}"/></Package>',
            )

    def run_submit(self):
        """Run the command line and check that neither log holds a secret."""
        arguments = ["submit.py", str(self.package), "--version", "26.12.108"]
        output = io.StringIO()
        with (
            mock.patch("sys.argv", [*arguments, "--product", "9TEST"]),
            contextlib.redirect_stdout(output),
            contextlib.redirect_stderr(output),
        ):
            code = submit.main()
        log = output.getvalue()
        for secret in HIDDEN:
            self.assertNotIn(secret, log)
            self.assertNotIn(secret, self.summary.read_text("utf-8"))
        return code, log

    def assert_refused(self, expected):
        """Expect a refusal that left no trace in the Store."""
        code, log = self.run_submit()
        self.assertEqual(code, 1, log)
        self.assertIn(expected, log)
        methods = {method for method, path in self.store.calls if path.startswith(APP)}
        self.assertLessEqual(methods, {"GET"})

    def test_an_update_changes_only_the_package_and_the_listing_text(self):
        code, log = self.run_submit()
        self.assertEqual(code, 0, log)
        self.assertIn("submission 2 (PreProcessing). It goes live after it passes", log)
        self.assertIn("Add the en-us listing", log)

        sent = copy.deepcopy(self.store.draft)
        old, new = sent["applicationPackages"]
        self.assertEqual(
            (old["id"], old["fileStatus"], new["fileName"], new["fileStatus"]),
            ("3", "PendingDelete", self.package.name, "PendingUpload"),
        )
        listing = sent["listings"]["ja-jp"]["baseListing"]
        text = submit.read_listings("26.12.108")["ja-jp"]
        self.assertEqual({key: listing[key] for key in text}, text)
        self.assertTrue(listing["releaseNotes"].endswith("/releases/tag/v26.12.108"))
        for key in ("title", "keywords", "images"):
            before = PUBLISHED["listings"]["ja-jp"]["baseListing"]
            self.assertEqual(listing[key], before[key])
        for key in ("pricing", "visibility", "targetPublishMode"):
            self.assertEqual(sent[key], PUBLISHED[key])

        with zipfile.ZipFile(io.BytesIO(self.store.upload)) as bundle:
            self.assertEqual(bundle.namelist(), [self.package.name])
            content = bundle.read(self.package.name)
        self.assertEqual(content, self.package.read_bytes())
        self.assertEqual(self.store.count("POST", "/submissions/2/commit"), 1)
        self.assertEqual(self.store.count("DELETE", "/submissions/2"), 0)

    def test_a_submission_in_progress_is_left_alone(self):
        self.store.app["pendingApplicationSubmission"] = {"id": "8"}
        self.assert_refused("Submission 8 is still at Certification")
        self.store.in_progress = "PendingCommit"
        self.assert_refused("Submit or delete that draft")

    def test_only_a_newer_msix_of_the_same_app_is_accepted(self):
        for version, name, expected in (
            ("26.12.107.0", "owayo.Hayatty", "The MSIX has version 26.12.107.0"),
            ("26.12.108.0", "someone.Else", "The Name in the MSIX does not belong"),
        ):
            with self.subTest(expected):
                self.write_package(version, name)
                self.assert_refused(expected)
        self.write_package()
        for version in ("26.12.108.0", "27.1.100.0"):
            with self.subTest(version):
                self.store.published["applicationPackages"][0]["version"] = version
                self.assert_refused(f"The Store already has version {version}")

    def test_an_unexpected_price_or_package_needs_partner_center(self):
        for price in ("Base", "", None, "Tier1012"):
            with self.subTest(price):
                self.store.published["pricing"]["priceId"] = price
                self.assert_refused("Expected a free app but found the prices")
        self.store.published["pricing"]["priceId"] = "Free"
        self.store.published["pricing"]["marketSpecificPricings"] = {"JP": "Tier2"}
        self.assert_refused("Expected a free app but found the prices")
        self.store.published["pricing"]["marketSpecificPricings"] = {}
        packages = self.store.published["applicationPackages"]
        packages.append(copy.deepcopy(packages[0]))
        self.assert_refused("Expected one x64 package but found ['x64', 'x64']")
        packages.pop()
        packages[0]["architecture"] = "Arm64"
        self.assert_refused("Expected one x64 package but found ['arm64']")

    def test_only_the_listing_text_can_come_from_the_repository(self):
        listings = Path(self.package.parent, "listings.toml")
        text = submit.LISTINGS.read_text("utf-8")
        listings.write_text(text + 'keywords = ["terminal"]\n', "utf-8")
        with mock.patch.object(submit, "LISTINGS", listings):
            self.assert_refused("listings.toml must set description, features")

    def test_a_draft_that_lost_something_is_not_committed(self):
        def without_images(draft):
            draft["listings"]["ja-jp"]["baseListing"]["images"] = []
            return draft

        def without_listing(draft):
            return draft | {"listings": {}}

        def with_another_price(draft):
            return draft | {"pricing": {"priceId": "Tier2"}}

        for save in (without_images, without_listing, with_another_price):
            with self.subTest(save.__name__):
                self.store.save = save
                code, log = self.run_submit()
                self.assertEqual(code, 1)
                self.assertIn("The draft lost a price, language or image", log)
                self.assertIsNone(self.store.draft)
                self.assertEqual(self.store.count("POST", "/submissions/2/commit"), 0)

    def test_a_publishing_hold_is_reported(self):
        self.store.published["targetPublishMode"] = "Manual"
        code, log = self.run_submit()
        self.assertEqual(code, 0, log)
        self.assertIn("it follows the publishing option in Partner Center", log)

    def test_the_first_version_is_published_by_hand(self):
        del self.store.app["lastPublishedApplicationSubmission"]
        self.assert_refused("Publish the first version")

    def test_a_failed_sign_in_stops_the_run(self):
        self.store.refuse["POST", "/tenant/oauth2/token"] = 401
        self.assert_refused("Could not sign in: HTTP 401")
        with mock.patch.dict(os.environ, {"AZURE_AD_APPLICATION_SECRET": ""}):
            self.assert_refused("Set AZURE_AD_APPLICATION_SECRET")

    def test_a_failure_before_the_commit_removes_only_the_new_draft(self):
        for method, path in (("PUT", f"{APP}/submissions/2"), ("PUT", "/upload")):
            with self.subTest(path):
                self.store.calls.clear()
                self.store.refuse = {(method, path): 403}
                code, log = self.run_submit()
                self.assertEqual(code, 1)
                self.assertIn("Deleted the unfinished draft 2", log)
                self.assertIsNone(self.store.draft)
                self.assertEqual(self.store.count("POST", "/submissions/2/commit"), 0)

    def test_a_broken_upload_does_not_reveal_its_address(self):
        self.store.drop.add("/upload")
        code, log = self.run_submit()
        self.assertEqual(code, 1)
        self.assertIn("Could not upload the package: no usable answer", log)
        self.assertIsNone(self.store.draft)

    def test_a_lost_draft_answer_reports_the_submission_without_changing_it(self):
        self.store.drop.add(f"{APP}/submissions")
        code, log = self.run_submit()
        self.assertEqual(code, 1)
        link = "https://partner.microsoft.com/dashboard/products/9TEST/submissions/2"
        for message in (log, self.summary.read_text("utf-8")):
            self.assertIn("POST /submissions failed", message)
            self.assertIn("submission 2", message)
            self.assertIn(link, message)
        self.assertEqual(self.store.count("GET", ""), 2)
        self.assertEqual(self.store.count("POST", "/submissions"), 1)
        self.assertFalse(
            any(method in {"PUT", "DELETE"} for method, _ in self.store.calls)
        )
        self.assertEqual(self.store.draft["status"], "PendingCommit")
        self.assertIsNone(self.store.upload)

        self.store.calls.clear()
        self.assert_refused("Submission 2 is still at PendingCommit")

    def test_when_the_draft_lookup_fails_the_original_error_is_preserved(self):
        self.store.drop.add(f"{APP}/submissions")
        answer = self.store.answer

        def fail_lookup(method, path, body):
            if path == APP and self.store.draft:
                return 503, {}
            return answer(method, path, body)

        self.store.answer = fail_lookup
        code, log = self.run_submit()
        self.assertEqual(code, 1)
        self.assertIn("POST /submissions failed", log)
        self.assertIn("https://partner.microsoft.com/dashboard/products/9TEST", log)
        self.assertEqual(self.store.count("GET", ""), 2)
        self.assertEqual(self.store.count("POST", "/submissions"), 1)
        self.assertEqual(self.store.count("DELETE", "/submissions/2"), 0)

    def test_a_draft_that_cannot_be_removed_is_reported(self):
        self.store.refuse = {
            ("PUT", "/upload"): 403,
            ("DELETE", f"{APP}/submissions/2"): 409,
        }
        code, log = self.run_submit()
        self.assertEqual(code, 1)
        self.assertIn("::warning::Check the unfinished draft", log)

    def test_a_rejected_commit_stays_in_partner_center(self):
        self.store.after_commit = ["CommitStarted", "CommitFailed"]
        self.store.errors = [{"code": "InvalidState", "details": "Sale pricing"}]
        code, log = self.run_submit()
        self.assertEqual(code, 1)
        self.assertIn("::error::InvalidState: Sale pricing", log)
        self.assertIn("Submission 2 stopped at CommitFailed", log)
        self.assertEqual(self.store.count("DELETE", "/submissions/2"), 0)

    def test_waiting_for_the_store_has_an_end(self):
        self.store.after_commit = ["CommitStarted"]
        code, log = self.run_submit()
        self.assertEqual(code, 1)
        self.assertIn("Submission 2 stopped at CommitStarted", log)
        self.assertEqual(self.store.count("DELETE", "/submissions/2"), 0)

    def test_a_lost_commit_answer_is_settled_by_the_status(self):
        self.store.drop.add(f"{APP}/submissions/2/commit")
        code, log = self.run_submit()
        self.assertEqual(code, 0, log)
        self.assertIn("::warning::POST /submissions/2/commit failed", log)
        self.assertEqual(self.store.count("POST", "/submissions/2/commit"), 1)

    def test_a_refused_commit_is_not_deleted_or_sent_again(self):
        self.store.refuse["POST", f"{APP}/submissions/2/commit"] = 409
        code, log = self.run_submit()
        self.assertEqual(code, 1)
        self.assertIn("Submission 2 stopped at PendingCommit", log)
        self.assertEqual(self.store.count("POST", "/submissions/2/commit"), 1)
        self.assertEqual(self.store.count("DELETE", "/submissions/2"), 0)


class ListingTest(unittest.TestCase):
    def test_both_languages_fit_the_store_limits(self):
        listings = submit.read_listings("26.12.108")
        self.assertEqual(set(listings), {"ja-jp", "en-us"})
        limits = {"shortDescription": 270, "description": 10_000, "releaseNotes": 1_500}
        for language, text in listings.items():
            with self.subTest(language):
                self.assertEqual(set(text), {*limits, "features"})
                for field, limit in limits.items():
                    self.assertTrue(0 < len(text[field]) <= limit, field)
                self.assertNotIn("{", text["releaseNotes"])
                self.assertLessEqual(len(text["features"]), 20)
                self.assertTrue(all(0 < len(line) <= 200 for line in text["features"]))
        self.assertEqual(len({len(text["features"]) for text in listings.values()}), 1)


if __name__ == "__main__":
    unittest.main()
