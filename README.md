# QuickCopy

**Fast, safe file copying for Windows File Explorer.** QuickCopy is a hidden clipboard helper for File Explorer plus a CLI, sharing a Rust copy engine with parallel transfers, cancellation, optional SHA-256 verification and local reports.

> **Status:** experimental. Use trusted local NTFS folders and disposable data while testing.

## Highlights

- **Explorer-native workflow:** Ctrl+C stays native; Ctrl+V is taken over only for supported local NTFS copy lists in Explorer folder views. Everything else keeps Explorer's normal paste.
- **Windows 11 context menu:** **Copy with QuickCopy** and **Paste with QuickCopy** appear in the compact right-click menu, with the classic verbs under **Show more options**.
- **Runs quietly:** starts hidden at Windows sign-in, lives in the notification area, and shows its window only for a paste job or a notice.
- **Finishes cleanly:** completed pastes hide the window and highlight the pasted files or folders in Explorer.
- **Safe by default:** skips existing files, never replaces them, inherits destination permissions, and leaves committed files in place after cancellation.
- **Fast engine:** bounded parallel workers, staged publication, cancellation, optional SHA-256 verification and local reports.
- **CLI available:** the same engine is available as `quickcopy.exe` when built from source for scripted copies.

## Install a release

Download the latest Windows x64 installers from [GitHub Releases](https://github.com/pritamdev-bit/Quick-Copy/releases):

- **`QuickCopy_<version>_x64-setup.exe`** (NSIS) installs for the current user under `%LOCALAPPDATA%\QuickCopy` and does not require administrator rights.
- **`QuickCopy_<version>_x64_en-US.msi`** (MSI) installs for all users under `Program Files\QuickCopy` and requires administrator rights.

Both installers add the hidden helper and desktop/Start Menu shortcuts, and offer to launch QuickCopy when setup finishes. QuickCopy registers per-user autostart and the classic Explorer verbs on first launch. Release builds are currently unsigned, so Windows SmartScreen may warn before running them.

The compact Windows 11 right-click menu still requires the separate sparse package registration described below; it is not registered by the NSIS or MSI installers yet.

## Requirements

- Windows 10 or Windows 11, x64, with fixed local NTFS volumes.
- Windows WebView2 runtime for the desktop app (the installers include the bootstrapper).
- For building from source: Rust stable for Windows MSVC, the Visual Studio C++ build tools and a Windows SDK.
- For the Windows 11 compact menu: Developer Mode for the loose sparse package, or a machine-trusted signing certificate for the signed sparse MSIX path.

## Build from source

Run these commands as a standard user from the project root in PowerShell.

### Desktop app

Install the Windows WebView2 runtime if it isn't already available. The Tauri app builds separately so the CLI doesn't need desktop dependencies.

```powershell
.\desktop\context-menu\install.ps1
.\desktop\target\release\quickcopy-desktop.exe
```

The install script builds the release desktop app and the native context-menu DLL, copies the DLL next to the executable, and registers the per-user sparse package that adds QuickCopy to the Windows 11 compact right-click menu. It uses Developer Mode loose registration when Developer Mode is enabled; otherwise it builds and signs a sparse MSIX and registers it (the self-signed certificate must be trusted by the machine, which may require an elevated prompt). Re-run the script after moving the release folder or changing the manifest; `-Uninstall` removes the modern menu package, `-Signed` forces the signed sparse MSIX path, and `-SkipBuild` reuses already-built release binaries.

QuickCopy starts as a hidden background helper in the notification area, registers itself to start hidden at Windows sign-in (per-user `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`), and registers the classic per-user Explorer context-menu verbs on each launch. Both registrations are rewritten on every launch so moving the executable keeps them valid. It shows no window until a paste job starts or a notice needs attention.

- **Ctrl+C / Ctrl+V:** Ctrl+C is never intercepted; Explorer copies normally and QuickCopy caches the file list. Ctrl+V is taken over only when the foreground window is an Explorer folder view, the clipboard is a supported local NTFS copy list (not cut or link-only), and the active folder is a valid trusted destination. Everything else — text, cut/move, links, unsupported items, menus, the address bar, other apps, or a busy job — keeps Explorer's native paste.
- **Context menu:** **Copy with QuickCopy** stages the selected supported items as an Explorer copy list without copying anything yet. **Paste with QuickCopy** appears on folders and folder backgrounds and pastes the clipboard into that folder. On Windows 11 the commands appear in the compact menu after running `desktop\context-menu\install.ps1`; a folder shows a **QuickCopy** flyout with both commands and the QuickCopy icon on the parent and children. The same verbs are registered as classic per-user verbs and appear under **Show more options** (and on Windows 10) without the package. Explorer launches a static `%1` verb once per selected item; QuickCopy collects those launches into one selection. Unsupported items are left out with a notice, and the clipboard is left unchanged when nothing is supported.
- **Paste behavior:** top-level files keep their names; top-level folders merge into existing folders; existing files are skipped and never replaced. New files inherit destination permissions. Completed files remain after cancellation. When a paste completes, QuickCopy hides its window and opens the destination in Explorer with the pasted top-level files and folders selected. Cancelled, failed or partial jobs keep the summary visible.
- **Window:** shows the destination, items, live progress, speed graph, counters and Cancel while copying, then the result, report path and collapsible skipped paths. Folder jobs also show processed files per second, and the graph reports a clipped peak when one large file would otherwise flatten the small-file phase. Closing the window hides it; closing during an active job cancels it and hides once workers settle. A completed paste hides automatically and reveals the pasted items in Explorer; use tray **Show QuickCopy** to reopen the last summary.
- **Tray:** left-click shows the window. Right-click for **Show QuickCopy**, **Verify copies (SHA-256)**, **Save a report** and **Exit**. Exit cancels and waits for an active job. The desktop app uses eight workers by default; verification and reports are off by default.

The background hook ignores injected input (automation, macros, remote tools). While QuickCopy's own window has focus, WebView2 suppresses the process's low-level keyboard hook; the window is not a paste target, and returning to Explorer restores shortcuts. Static Explorer verbs are limited to 100 selected items. Reports contain file paths and are written under `%LOCALAPPDATA%\QuickCopy\Reports`; review and remove old reports yourself.

### Command line

```powershell
cargo build --release --locked
.\target\release\quickcopy.exe --help
.\target\release\quickcopy.exe ".\src" ".\target\demo-copy" --workers 4 --verify
```

This copies the project's Rust files, for example `.\src\main.rs` to `.\target\demo-copy\main.rs`. A second run skips existing files.

For your own files, replace `.\src` with **an existing source file or folder** and `.\target\demo-copy` with your destination folder. QuickCopy creates missing destination directories. To check a source path in PowerShell, run `Test-Path -LiteralPath ".\src"` with your path. It should return `True`.

Passing a single file places it under its original name in the output directory. Use ordinary drive-letter paths or relative paths without `..`. The app rejects overlapping directory trees, redirected destination paths and device or network paths.

### Options

| Flag | Behavior |
|---|---|
| `--workers N` | Copy up to 1–16 files at once. Default: 1 in the CLI and 8 in the desktop app. Try 4–8 for a tree with many small files on an SSD. A single file always uses one worker. |
| `--verify` | Compare stream names, lengths and SHA-256 hashes before committing each new file. |
| `--report` | Save file paths, outcomes and a summary under `%LOCALAPPDATA%\QuickCopy\Reports` after scanning. Off by default for privacy. |
| `--profile` | Print elapsed time and cumulative time in each copy stage. Worker timings overlap, so their sum can exceed elapsed time. |

Reports inherit the local profile folder's permissions. Both apps cap a report at 4 MiB and stop creating reports when the folder contains 10 entries. Review and remove old reports yourself. A warning identifies skipped, failed or truncated reports. Copying can continue without a report. Reports are disabled if their directory overlaps either copy path.

### Copy behavior

- Existing regular files are skipped, even when their contents differ. `--verify` checks **new copies only**. It compares stream names, lengths and SHA-256 hashes before the final rename. It adds read traffic and takes longer.
- Source links, junctions, EFS-encrypted entries, offline placeholders and locked files encountered during traversal are reported as skips. Unsupported roots and other errors stop the job. Directory traversal is limited to 256 levels.
- New files inherit destination permissions. A more permissive destination can expose private data. The app does not reproduce the source's permission lists, directory metadata or hard-link relationships.
- Each file stages in its destination directory. QuickCopy checks for enough space to leave **1 GiB** free, conservatively counting the full lengths of other in-flight files. Other processes can consume space during the job.
- Press **Ctrl+C** to request cancellation. Completed files and directories remain. If a temporary file cannot be removed safely, the error includes its path. Review unexpected `.fcpart` files manually; a matching suffix alone cannot establish ownership.
- A first pass counts files and estimates main-stream bytes. The copy pass streams entries through a queue capped at twice the worker count. If the source inventory differs between passes, QuickCopy reports the change at the end. Already committed files remain. This check is best effort.
- Terminal speed reflects bytes transferred, including work that might later fail verification. The final committed byte count includes named streams and excludes skips and failed transfers. Skips include unsupported directories; file failures exclude job-level errors such as directory access failures.

Exit codes: `0` completed (check the skip count), `1` failed or partially completed, `2` invalid arguments, `130` cancelled.

**Limits:** use static files and trusted directories. Path checks cannot guarantee safety if another process maliciously redirects a directory during the operation. QuickCopy does not take a snapshot or guarantee power-loss recovery. Keep independent backups.

## Build installers and release

The GitHub Actions [release workflow](./.github/workflows/release.yml) builds the NSIS and MSI installers on `windows-latest` and attaches them to a GitHub Release when a version tag is pushed. Push a tag that matches the `version` in `desktop/tauri.conf.json`:

```powershell
git tag v0.1.2
git push origin main --tags
```

You can also run the workflow manually (`workflow_dispatch`) to download the installers as build artifacts without creating a release. The [CI workflow](./.github/workflows/ci.yml) runs formatting, Clippy, tests and the history tests on pushes and pull requests.

To build the installers locally, install the pinned Tauri CLI and run the bundle step from `desktop`:

```powershell
npm install --global @tauri-apps/cli@2.13.1
Set-Location desktop
tauri build --bundles nsis,msi
```

The installers are written to `desktop\target\release\bundle\nsis` and `desktop\target\release\bundle\msi`. The release builds are currently unsigned, so Windows may show a SmartScreen warning. The MSI installs per machine; the NSIS installer installs for the current user. The NSIS uninstaller and the MSI cleanup component remove the per-user autostart value and classic context-menu verbs for the uninstalling account.

## Check the build

```powershell
cargo fmt --all -- --check
cargo fmt --manifest-path desktop/Cargo.toml -- --check
cargo fmt --manifest-path desktop/context-menu/Cargo.toml -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --manifest-path desktop/Cargo.toml --locked --all-targets -- -D warnings
cargo clippy --manifest-path desktop/context-menu/Cargo.toml --locked --all-targets -- -D warnings
cargo test --locked
cargo test --manifest-path desktop/Cargo.toml --locked
node --test desktop/tests/history.test.mjs
```

The graph tests use Node.js 24. Building and running the desktop app requires no JavaScript package installation. See the [Windows desktop smoke checks](./desktop/tests/windows.md) for the clipboard takeover, context-menu, fallback, tray and cancellation checks.

Tests use disposable local NTFS directories. They exercise concurrent writers, queue cancellation, named streams, verification failure, cleanup, overlap, long paths and CLI reports. Windows fixtures use `mklink /J` for junctions, `fsutil` for sparse files and `icacls` to temporarily deny listing one test directory. Storage failures are injected before commit.

## Reproduce the D: baseline

Run from the project root on D: with at least 3 GiB available. This writes several GiB cumulatively over 45 timed copies. It uses dedicated temporary directories and removes each output after validation.

```powershell
cargo build --release --locked --bins --example baseline
.\target\release\examples\baseline.exe
```

The harness rotates the release CLI, Robocopy and Robocopy `/MT:16` over five rounds per dataset. It checks relative paths, empty directories, file sizes, contents, attributes and modification times outside the timed interval. Generated files have only their main stream. Timings and fixture manifests go to `target\baseline`. The CLI runs without `--verify` for parity.

After an interruption, `.\target\release\examples\baseline.exe --resume small` appends missing cases for that dataset to the existing CSV. Substitute `large` or `mixed` as needed. Use the same build and fixture settings. Running without arguments starts a new timing log.

To compare worker counts on a short workload, then time one setting on the full small-file dataset, use PowerShell 7:

```powershell
.\scripts\profile.ps1 -Workers 1,2,4,8,16
.\target\release\examples\baseline.exe --workers 4 small
```

The worker-specific benchmark runs QuickCopy only and writes a separate `target\baseline\workers-4\small` directory. Substitute `mixed` or `large` for the other datasets.

## Project layout

- `src/` — shared Rust copy engine and CLI.
- `desktop/` — Tauri v2 background helper, tray integration and popup UI.
- `desktop/context-menu/` — native `IExplorerCommand` DLL, sparse package manifest and install script for the Windows 11 compact menu.
- `desktop/installer/` — NSIS uninstall hook and WiX cleanup fragment for the installers.
- `.github/workflows/` — CI checks and tag-triggered NSIS/MSI release builds.
- `tests/` — engine integration tests.
- `examples/baseline.rs`, `scripts/` — benchmark harness and profiling helpers.
- `plan.md`, `baseline.md`, `plan-review.md` — implementation plan, benchmark results and Windows safety review.

## License

[MIT](./LICENSE)

See the [baseline results](./baseline.md), [implementation plan](./plan.md) and [Windows safety review](./plan-review.md).
