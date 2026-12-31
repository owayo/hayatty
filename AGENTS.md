# Hayatty

Hayatty is designed to be a **fast, lightweight terminal**. Keep startup fast, typing and tab switching responsive even under heavy output, and memory use low.

If a proposed feature conflicts with these goals, explain the expected impact and ask the user whether to proceed. Wait for explicit approval before implementing it.

- The Rust workspace under `spike/` contains the native Hayatty desktop app, custom terminal core and verification tools. Start the app with `make run` or run the headless checks with `make run ARGS=--check`.
- Run `make help` at the repository root for development commands. Tool versions are pinned in the root `mise.toml`. After changing them, run `mise lock -p windows-x64 -p macos-arm64 -p linux-x64` and commit `mise.lock` alongside the configuration. Check the Windows NSIS archive URL and SHA-256 against the upstream release.
- Use a mise release that reads lockfile format 5 (verified with 2026.12.3). If mise warns that the format is unsupported, update mise before setup. Older versions can rewrite the file and discard checksums for other platforms.
- Run `make setup` before the first build and `make ci` before submitting changes on Windows x64 or Apple silicon. Linux CI runs `make ci-linux` to check formatting across the workspace, run Clippy and tests on the portable crates, run Clippy on the app for Windows and macOS (`make check-targets`) and check the Store submission script.
- Whenever you run depup, inventory all dependency manifests with `git ls-files --cached --others --exclude-standard`. Include `packaging/Directory.Packages.props` for ConPTY. Keep its version, archive and both member hashes together and verify them with `make test-install`. Include each nested manifest directory in the root `.depup` using forward slashes, even for standalone samples and Cargo workspace members. Compare that inventory with the directories and files reported by `mise exec -- depup --include-pinned --dry-run --verbose`. Check manifests without dependencies separately, since depup omits them from its package summary. Run the GitHub Actions check separately at the root.
- Use `make test-install` to exercise the installer in a temporary directory. `install.bat`, `install.sh` and `make install` install the desktop app and run its synthetic checks. Use `make verify-install` to check the installed copy. Windows uses NSIS for the default per-user installation. Set a temporary `INSTALL_DIR` for tests that should leave the Start menu and desktop alone.
- `make installer` builds local packages. Test the manual Release workflow with `dry_run` enabled.
- After publishing to GitHub Releases, a production Release run updates the Homebrew cask and submits the MSIX and the text in `packaging/store/listings.toml` to Microsoft Store. When a change affects what the listing says about the Store edition, update both languages in the same change.
- After replacing the source PNGs in `assets/icons/`, run `make icons` and commit the updated ICO, ICNS and `docs/images/app.png` together.
- Keep terminal recordings and screen dumps outside the repository. They can contain private output. Use synthetic data for tests.
- Keep Hayatty's memory footprint low. Avoid increasing idle memory when adding features. Load optional resources on demand, render only visible items, bound caches and release temporary data when the feature closes. Reuse system fonts and shared resources across tabs. Review allocation and lifetime changes even when measurements are out of scope.
- Keep performance measurements separate from setup, tests and CI. Run `make measure-ui` on an idle desktop before and after UI changes. Compare the same scene, size and scaling across several runs.
- When the machine is under heavy load, do not hold a change back for detailed measurements. Check briefly that it works and is not clearly slower, state in the pull request what was not measured, then merge it and close its issue. Add the remaining measurements to the single open `measurement` issue, as described under [GitHub Issues](#github-issues). Run them later on an idle desktop and post the results there.
- Keep the default Japanese `README.md` and English `README.en.md` in sync.
- Record each new decision in `docs/adr/NNNN-topic.md`. Add its number, title, status and link to `docs/adr/README.md`, then add a summary and link to `docs/adr/12-decisions.md` and update its index. Check both the headings and the index with `mise exec -- cargo test --locked --manifest-path spike/Cargo.toml -p hayatty --test adr_index`.

## GitHub Issues

When opening an issue, add `Windows`, `macOS` or both according to where the problem occurs or the requested change applies. Use both labels for shared features, project-wide documentation and common CI checks. Ignore platforms mentioned only for comparison or testing.

Add `measurement` as well when the issue collects performance measurements, such as a comparison of releases or the values left to measure after a change.

Keep all the values left to measure in one open issue, however many changes they cover. Before opening one, run `gh issue list -R owayo/hayatty --label measurement --state open`. If an issue is open, add a section for the change to its body instead of opening another. Give the commits to compare, the commands, scenes and number of runs that differ from the shared conditions at the top, and the results that would need a follow-up. Read the body again right before editing it, because other sessions may have added a section. If several are open, merge them into one and close the others as duplicates. Only a comparison of a release with other terminals keeps its own issue, because two machines update its status table in turn.

Choose the matching template on GitHub. With the CLI or API, specify the OS labels explicitly alongside any category labels. For both platforms, pass `--label Windows --label macOS` to `gh issue create`. Verify the labels after creation and update them if the scope changes.
