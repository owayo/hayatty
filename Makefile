# The prototype stays in spike/ so its build outputs and local data stay together.
.DEFAULT_GOAL := help

MANIFEST := spike/Cargo.toml
CARGO_FLAGS ?= --locked
MISE ?= mise
CLI_FLAGS = $(CARGO_FLAGS) --manifest-path $(MANIFEST) -p hayatty
CLI_TARGET := $(if $(CARGO_TARGET_DIR),$(CARGO_TARGET_DIR),spike/target)
ifeq ($(OS),Windows_NT)
INSTALL_DIR ?= $(LOCALAPPDATA)/Programs/Hayatty
# Windows 11 blocks script files by default. This applies to each process only.
POWERSHELL := powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File
INSTALLER = $(RUN) $(POWERSHELL) packaging/local-windows.ps1
EXE := .exe
PYTHON ?= python
else
ifeq ($(shell uname -s),Darwin)
ifneq ($(shell uname -m),arm64)
$(error Hayatty requires Apple silicon on macOS)
endif
endif
INSTALL_DIR ?= /Applications
INSTALLER := bash packaging/local-macos.sh
EXE :=
PYTHON ?= python3
endif
export INSTALL_DIR
ifeq ($(SYSTEM_TOOLS),1)
RUN :=
else
RUN := $(MISE) exec --
endif

.PHONY: setup build release icons run measure-ui install installer dev verify-install test-install uninstall test lint fmt fmt-check check ci help

setup: ## Install the toolchain (mise) and dependencies
ifneq ($(SYSTEM_TOOLS),1)
	$(MISE) install
endif
	$(RUN) cargo fetch $(CARGO_FLAGS) --manifest-path $(MANIFEST)

build: ## Build a debug binary
	$(RUN) cargo build $(CARGO_FLAGS) --workspace --manifest-path $(MANIFEST)

release: ## Build a release binary
	$(RUN) cargo build --release $(CARGO_FLAGS) --workspace --manifest-path $(MANIFEST)

icons: ## Export the README, Windows and macOS icons
	$(RUN) cargo run $(CARGO_FLAGS) --manifest-path $(MANIFEST) -p hayatty-icons --features export

run: ## Run the debug binary (arguments via ARGS="...")
	$(RUN) cargo run $(CLI_FLAGS) -- $(ARGS)

measure-ui: ## Measure a synthetic desktop session and write a timestamped JSON report
	$(RUN) cargo run $(CLI_FLAGS) --release --features measure-ui -- --measure-ui "$(CLI_TARGET)"

.PHONY: compare-builds test-compare-builds
compare-builds: ## Alternate UI measurements of two commits or builds (ARGS="BEFORE AFTER")
	$(RUN) $(PYTHON) scripts/compare-builds.py --target "$(CLI_TARGET)" $(ARGS)

test-compare-builds: ## Check the comparison of two builds without opening a window
	$(RUN) $(PYTHON) -B scripts/test_compare_builds.py

.PHONY: measure-pty comparison-inputs measure-history
measure-history: ## Compare inline and shared history compression with 150 MB of ASCII
	$(RUN) cargo run $(CARGO_FLAGS) --manifest-path $(MANIFEST) -p hayatty-bench --release --example history-throughput

comparison-inputs: ## Build the log generator for throughput comparisons
	$(RUN) cargo build $(CARGO_FLAGS) --manifest-path $(MANIFEST) -p hayatty-bench --release --example throughput-inputs --target-dir "$(CLI_TARGET)"

measure-pty: comparison-inputs ## Measure terminal, PTY and window stages on an idle desktop
ifeq ($(OS),Windows_NT)
	$(RUN) cargo build $(CARGO_FLAGS) --manifest-path $(MANIFEST) -p hayatty-pty --bin hayatty-emit --release --target-dir "$(CLI_TARGET)"
endif
	$(RUN) cargo run $(CLI_FLAGS) --release --features measure-ui --target-dir "$(CLI_TARGET)" -- --measure-pty "$(CLI_TARGET)"

ifeq ($(OS),Windows_NT)
.PHONY: compare-cmd
compare-cmd: comparison-inputs ## Compare throughput, CPU and memory with Windows Command Prompt
	$(RUN) cargo build $(CLI_FLAGS) --release --target-dir "$(CLI_TARGET)"
	$(POWERSHELL) scripts/compare-cmd.ps1 -Target "$(CLI_TARGET)" $(ARGS)

.PHONY: store store-check
store store-check: ## Build a Store MSIX or validate a test package with store-check
	$(RUN) cargo build $(CLI_FLAGS) --release --features store --target-dir "$(CLI_TARGET)/store"
	$(POWERSHELL) packaging/store/package.ps1 -Binary "$(CLI_TARGET)/store/release/hayatty.exe" $(if $(filter store-check,$@),-TestOnly)
endif

ifneq ($(OS),Windows_NT)
ifeq ($(shell uname -s),Darwin)
.PHONY: compare-ghostty compare-ghostty-resources build-comparison
build-comparison: comparison-inputs ## Build Hayatty and the log generator for Ghostty comparisons on macOS
	$(RUN) cargo build $(CLI_FLAGS) --release --target-dir "$(CLI_TARGET)"

compare-ghostty: build-comparison ## Compare terminal throughput with Ghostty on an idle Mac
	/usr/bin/python3 -I scripts/compare-ghostty.py "$(CLI_TARGET)"

compare-ghostty-resources: build-comparison ## Compare memory and CPU use with Ghostty on an idle Mac
	/usr/bin/python3 -I scripts/compare-ghostty.py "$(CLI_TARGET)" --resources
endif
endif

installer: ## Build the desktop installers and portable archive in dist
	$(RUN) cargo build $(CLI_FLAGS) --release --target-dir "$(CLI_TARGET)"
ifeq ($(OS),Windows_NT)
	$(RUN) $(POWERSHELL) packaging/package-windows.ps1 "$(CLI_TARGET)/release/hayatty.exe"
else
	bash packaging/package-macos.sh "$(CLI_TARGET)/release/hayatty"
endif

install: ## Install the release app to INSTALL_DIR and run its checks
	$(RUN) cargo build $(CLI_FLAGS) --release --target-dir "$(CLI_TARGET)"
	$(INSTALLER) install "$(CLI_TARGET)/release/hayatty$(EXE)"

dev: ## Install the debug app to INSTALL_DIR and run its checks
	$(RUN) cargo build $(CLI_FLAGS) --target-dir "$(CLI_TARGET)"
	$(INSTALLER) install "$(CLI_TARGET)/debug/hayatty$(EXE)"

verify-install: ## Check the installed app without rebuilding
	$(INSTALLER) verify

test-install: ## Test installation, update and removal in a temporary directory
	$(RUN) cargo test $(CLI_FLAGS) --test local_install

uninstall: ## Remove the managed app from INSTALL_DIR
	$(INSTALLER) uninstall

test: ## Run the tests
	$(RUN) cargo test $(CARGO_FLAGS) --workspace --manifest-path $(MANIFEST)

lint: ## Run clippy with warnings as errors
	$(RUN) cargo clippy $(CARGO_FLAGS) --workspace --all-targets --features hayatty/measure-ui --manifest-path $(MANIFEST) -- -D warnings

fmt: ## Format the code (rewrites files)
	$(RUN) cargo fmt --manifest-path $(MANIFEST) --all

fmt-check: ## Check the formatting (no changes)
	$(RUN) cargo fmt --manifest-path $(MANIFEST) --all -- --check

check: fmt-check lint ## Run fmt-check and lint (no changes)

ci: check test ## Run the same checks as CI (no changes)

.PHONY: test-store-submit
test-store-submit: ## Check the Store submission script against a local stand-in
	$(RUN) $(PYTHON) -B packaging/store/test_submit.py

.PHONY: test-homebrew
test-homebrew: ## Check the Homebrew cask update without publishing
	$(RUN) actionlint .github/workflows/release.yml .github/workflows/homebrew.yml
	$(RUN) $(PYTHON) -B packaging/test_publish.py
	$(RUN) $(PYTHON) -B packaging/homebrew/test_update.py

.PHONY: check-notices
check-notices: ## Check the distributed Rust licenses against the locked dependencies
	$(RUN) cargo fetch --locked --manifest-path $(MANIFEST)
	$(RUN) $(PYTHON) -B packaging/test_notices.py
	$(RUN) $(PYTHON) -B packaging/notices.py --check

# Nothing is linked, so Linux can find errors in the code for either OS without waiting for its
# runner. The variable makes build.rs skip the C code, which needs Apple's headers.
.PHONY: check-targets
check-targets: export HAYATTY_CHECK_ONLY := 1
check-targets: ## Run Clippy on the app for Windows and macOS on any OS
	$(RUN) cargo clippy $(CLI_FLAGS) --all-targets --features measure-ui --keep-going --target x86_64-pc-windows-msvc --target aarch64-apple-darwin -- -D warnings

.PHONY: ci-linux
ci-linux: fmt-check test-store-submit test-homebrew test-compare-builds check-notices check-targets ## Check all formatting, lint and test portable crates and lint the app for both OSes on Linux
	$(RUN) cargo clippy $(CARGO_FLAGS) --workspace --exclude hayatty --all-targets --features hayatty-icons/export --manifest-path $(MANIFEST) -- -D warnings
	$(RUN) cargo test $(CARGO_FLAGS) --workspace --exclude hayatty --manifest-path $(MANIFEST)

help: ## Show this help
	@echo Hayatty development tasks
ifeq ($(OS),Windows_NT)
	@powershell.exe -NoProfile -Command "Select-String -Path Makefile -Pattern '^[a-zA-Z0-9_-]+:.*?## ' | ForEach-Object { $$_.Line -replace ':.*?## ', '  ' }"
else
	@awk -F ':.*## ' '/^[a-zA-Z0-9_-]+:.*## / { printf "  %-12s %s\n", $$1, $$2 }' $(MAKEFILE_LIST)
endif
	@echo Tool versions are pinned in mise.toml. Run make setup first.
	@echo Windows installs to LocalAppData/Programs/Hayatty. macOS installs to /Applications.
	@echo Set INSTALL_DIR for an isolated install without a Start menu shortcut.
	@echo Set DESKTOP_SHORTCUT=0 or 1 to override the Windows desktop shortcut preference.
