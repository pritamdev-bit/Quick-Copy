# QuickCopy — Windows implementation plan (v5)

**Current milestone:** the [Tauri desktop app and CLI](./README.md) share the same engine. The desktop app is now a hidden clipboard helper for File Explorer: Ctrl+C stays native, Ctrl+V is taken over only for supported copy lists in Explorer folder views, and context-menu verbs cover copy and paste. Four workers met the provisional speed goals in the [D: → D: follow-up](./baseline.md); the desktop app now defaults to eight workers and the CLI defaults to one until the resource and large-tree tests are complete.

The [Windows readiness review](./plan-review.md) reproduced data loss in the v4 starter. The new implementation uses `CopyFileExW` and `MoveFileExW`. Release testing is still pending.

## First release

- **Users and storage:** one job at a time, standard user privileges, trusted folders on fixed local NTFS volumes. The primary use case is C: → D: on one SSD. Exclude locations where another user can redirect paths during a job.
- **CLI:** `quickcopy <source> <destination-folder> [--verify]`. A file goes into the destination under its original name. A directory copies its contents, including empty subdirectories, directly into the destination. Show this mapping before the UI starts a job.
- **Desktop helper:** run hidden in the notification area. Ctrl+C is never swallowed; Ctrl+V is taken over only for a supported local NTFS copy list pasted into an Explorer folder view, otherwise Explorer pastes natively. Per-user context-menu verbs provide **Copy with QuickCopy** and **Paste with QuickCopy** in the classic menu, and a per-user sparse package adds the same commands to the Windows 11 compact menu. The window appears only for a paste job or a notice; a completed paste hides the window and reveals the pasted top-level items in Explorer. The tray holds Show, Verify, Save a report and Exit. Starts hidden at sign-in via the per-user Run key by default. Eight workers by default.
- **Conflicts:** skip existing regular files and report each path and reason. A skip says nothing about whether the contents match. Report file/directory type conflicts as errors. Never delete, rename or write to the source, replace a destination file, or mirror deletions.
- **File fidelity:** preserve ordinary file data, NTFS named streams (including `Zone.Identifier`), supported file attributes and last-write times. New files and directories use destination permissions; warn that a broader destination ACL can expose copied data. Exclude source ACL/owner replication, directory metadata replication and hard-link topology. Copy ordinary hard-linked files independently.
- **Unsupported inputs:** report and skip encrypted (EFS) files, offline placeholders, links and other reparse points. Reject unsupported roots, network shares, mapped network drives, removable storage and non-NTFS volumes. Exclude live databases and other files that need a consistent snapshot.
- **Failure boundary:** commit each file separately. Completed files and created directories remain after cancellation. Report any residual temporary files. A crash or power loss can leave partial work; the app provides no whole-job rollback or power-loss durability guarantee.

## Phase 0 — Safe fixtures and baseline

The [machine snapshot](./plan-review.md#system-feasibility-and-performance) recorded **11.3 GiB free on C:** and **67.7 GiB on D:** on 23 December 2026. Recheck before every run. The old three-file dataset could exceed the free space on C:.

- [x] Create dedicated, disposable source and output folders on D: first. Start with 5,000 small files (1–50 KiB), two 128 MiB files and a mixed tree with empty files and folders. Record the generator seed, relative paths, sizes and expected contents. Generate and run one dataset at a time.
- [x] Budget space for source, output, reports and a free-space reserve. Retire only test outputs known to belong to the harness. Defer C: → D: until there is headroom.
- [x] Record [D: → D: baseline timings](./baseline.md) for QuickCopy and Robocopy with and without `/MT:16`. Validate all outputs and set initial speed goals.
- [ ] Time Explorer separately. Keep Defender enabled. Measure resource use and responsiveness, then set budgets. Treat matching `robocopy /MT:16` and beating Explorer as hypotheses.

**Done when:** the fixture generator and output checks are repeatable, and the baseline table records the dataset, route, tool, elapsed time and validation result. Mark any deferred route explicitly.

## Phase 1 — Single-worker Windows CLI

### Validate before writing

- [x] Create a Rust project with `windows-sys`, `ctrlc`, `Cargo.lock` and a Windows integration-test target. Isolate Win32 calls and callback lifetimes in `src/win.rs`. Use `args_os`, native paths and wide-character APIs throughout.
- [x] Check cancellation before scanning or creating anything. Validate the source, destination and each existing parent, including the nearest existing ancestor of a new destination. Reject ambiguous, device, drive-relative and unsupported paths. Use a consistent long-path strategy through cleanup and respect filename component limits.
- [x] For directory copies, reject equal roots and nesting in **either** direction before any write. Compare resolved path components and the volume/file IDs of roots against the opposite ancestor chain. Check aliases and case variants. For a file, reject a final path that refers to the source itself.
- [x] Reject reparse points in roots and destination components. Recheck parents before creating directories, staging and committing. Stop on validation errors. These checks cannot secure a tree under hostile concurrent modification; keep that case outside v1.
- [x] Use `GetDiskFreeSpaceExW` for space available **to the caller**. Check each file including named streams against a 1 GiB reserve. Space checks are estimates. Stop scheduling on disk-full or volume loss.

### Copy one file

1. **Inspect.** Distinguish an existing regular file, incompatible entry, missing path and lookup failure. Record source identity, length and last-write time. Skip locked or unsupported files with a reason. Treat access and metadata errors as failures.
2. **Stage.** Generate a short random sibling name per attempt, e.g. `.qc-<random>.fcpart`. Call [CopyFileExW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-copyfileexw) with `COPY_FILE_FAIL_IF_EXISTS`. Never allow a decrypted fallback. On a confirmed name collision, choose another name with a bounded retry count. Never modify the colliding entry.
3. **Track and cancel.** Use the [progress callback](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nc-winbase-lpprogress_routine). Add only the change in cumulative `TotalBytesTransferred` for this attempt. Return `PROGRESS_CANCEL` when requested. Windows controls chunk size and callback frequency; measure cancel latency.
4. **Check.** Recheck source identity, length and last-write time after transfer and any verification. Discard staged output on detected change. With `--verify`, compare the stream names, lengths and hashes of the source and staged file **before** committing. Check cancellation during verification. Document that change detection is best effort.
5. **Commit.** Close application handles that block the move, revalidate the destination and check cancellation. Call [MoveFileExW(temp, final, 0)](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw) in the same directory. This is the final protection against replacement. Never use `std::fs::rename` here. A confirmed late file conflict is a skip; other move errors are failures. Count the file as committed only after success, even if cancellation races that success.
6. **Clean up.** Capture the original Win32 error immediately. On every exit before commit, including a failed move, remove only a temp known to belong to this attempt. Windows may already have removed it on cancellation. If ownership is uncertain or deletion fails, report the path and reason. Never sweep files by suffix or PID. Report suspected leftovers from interrupted jobs for manual review.

### Required regression tests

Use tiny isolated NTFS fixtures and deterministic test hooks between staging and commit. Implement root validation and pre-cancel tests before enabling full directory traversal.

| Test from the [v4 review](./plan-review.md#what-happened-on-windows) | Required result |
|---|---|
| Another file appears at the final name during copying | Its contents stay intact; one conflict reported; no committed bytes for that file. |
| Destination is inside the source | Reject before writing. Also test equality, reverse nesting, case and aliases. |
| Source contains a named stream | Main data and named stream contents survive the move. |
| A directory appears at the final name | Report the failed commit; leave the directory intact; clean up or report the owned temp. |
| Cancellation is already set | Return cancelled with no new files or folders. |
| Repeat the same job | Zero newly committed bytes; every skip has a path and reason. |

**Done when:** all six tests pass on Windows. Compare source data and pre-existing output with their original fixtures after each case. Also test temp-name collisions, verification failure and a cleanup failure. Re-estimate the remaining work using the results.

## Phase 2 — Directory copying and accurate results

- [x] Walk incrementally with `std::fs::read_dir` and an explicit stack. Inspect Windows reparse attributes **before descent**. Prune and report unsupported source entries. Validate each output path and create directories as needed. A failed parent stops the job. This avoids [walkdir 2.5.1 opening a directory before yielding its entry](https://docs.rs/walkdir/2.5.1/src/walkdir/lib.rs.html#879-913).
- [x] Use a cancellable counting pass, then a streaming copy pass. Report observed changes between passes. Support opt-in per-job reports outside both trees with a size and count cap, and warn on report failure or truncation.
- [x] Track scanned, committed, skipped and failed files separately from bytes transferred and bytes committed. Use transferred-byte deltas for speed. Label the main-stream estimate. Cover empty trees, zero-byte files and all-skipped jobs.
- [x] Wire Ctrl+C through scanning, directory creation, dispatch, transfer, verification and commit. Return `completed`, `partial`, `cancelled` or `failed`, with skip counts, cleanup warnings and documented CLI exit codes.
- [x] Test junctions, redirected parents, long and near-limit names, Unicode, read-only files, sparse files, changing inventories, locked files and inaccessible subtrees. Check streams and timestamps after closing files.
- [ ] Exercise actual EFS files, differing inherited destination permissions and native symbolic links on a suitable Windows test system. EFS and offline skip rules currently have attribute-level tests. Inherited destination permissions and native symbolic links passed on this machine; actual EFS encryption is not supported here (`cipher /e` returns "The request is not supported").
- [x] Test cancellation during scanning, on the first callback reaching 1%, 50% or 99%, during verification and before commit. Inject disk-full, permission and device failures before commit. **Never fill a live volume or unplug a drive holding real data.**

**Done when:** the serial engine passes the directory and failure tests. No partial file becomes a final file. Every detected incomplete copy and cleanup failure appears in the result. Re-run Phase 1 tests before adding workers.

## Phase 3 — Bounded concurrency and benchmarks

- [x] Feed a bounded queue from the streaming walk. Validate `1..=16` and reject `0`. Start with one worker. Stop dispatch on fatal errors, cancel in-flight work where possible and join workers before the summary.
- [x] Test concurrent commits, skips, cancellation, worker failure and competing processes targeting the same filenames. Compare 1, 2, 4, 8 and 16 workers on a short workload. Rerun the three original datasets with four workers.
- [x] Test 500,000 tiny files, including all-skipped and many-error runs, only after checking space. Record peak memory, handle count, CPU, disk activity, responsiveness and cancellation latency. First copy: 459.2 s, 500,000 copied, 6.7 MB peak working set, 113 handles, 1,121.5 s CPU; all-skipped repeat: 147.4 s, 500,000 skipped, 5.2 MB peak working set, 60 handles; cancellation during copying: 0.24 s; 10,000-file test with 1,000 locked files: 9,000 copied, 1,000 skipped, 5.6 s.
- [x] Choose the default worker count after resource testing. Test `COPY_FILE_NO_BUFFERING` separately for large files only if measurements justify it. Leave manual chunk sizing, split-file writes and ReFS block cloning out of this release. Desktop default is 8 after the 4/6/8/12 sweep and 500k resource test; `COPY_FILE_NO_BUFFERING` was not justified because the cold-ish bottleneck is per-file metadata, not large-file throughput.

### Benchmark protocol

1. Use identical static inputs and a fresh empty destination for each timed run. Compare Explorer, the release CLI and [Robocopy](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/robocopy) with `/E /COPY:DAT /XJ /R:0 /W:0 /NP /NFL /NDL`, both with and without `/MT:16`.
2. Rotate tool order. Separate first runs from warm runs. Collect at least five timings per case and report median and range. Include scanning and final commit. Keep protection enabled and record observed Defender activity.
3. Validate file counts, contents and expected metadata outside the timed run. Reject mismatches and Robocopy exit codes ≥8. Measure verification overhead and repeat/skip behavior separately.

**Done when:** the safety tests pass at the selected concurrency, resource use stays within budget, and measured results explain where QuickCopy gains or loses time. Publish speed claims only for tested workloads and routes.

## Phase 4 — Tauri v2 background clipboard app

- [x] Run the Rust engine off the UI thread. Rust owns the clipboard snapshot, destination resolution, job IDs and notices. Reject stale job IDs and concurrent starts. Revalidate the destination and source items inside the worker before any write.
- [x] Launch hidden with no window. Register per-user Explorer verbs (`Copy with QuickCopy`, `Paste with QuickCopy`) under `*\shell`, `Directory\shell` and `Directory\Background\shell` on every launch so the executable path stays current. Register the hidden helper to start at sign-in via the per-user Run key by default. Add a native `IExplorerCommand` COM DLL and per-user sparse package for the Windows 11 compact menu (`desktop/context-menu/install.ps1`), keeping the classic verbs as fallback. Limit [AppManifest and capabilities](https://v2.tauri.app/security/capabilities/) to `snapshot` and `cancel` in the main window, with a restrictive [content security policy](https://v2.tauri.app/security/csp/), local assets and text-only paths and errors.
- [x] Never swallow Ctrl+C. Cache `CF_HDROP` snapshots from `AddClipboardFormatListener`/`WM_CLIPBOARDUPDATE` on a message-only window thread, falling back to a direct read when the clipboard sequence number differs. Treat Explorer's `DROPEFFECT_COPY | DROPEFFECT_LINK` (5) as a copy; reject only a move bit or a link without copy.
- [x] Take over Ctrl+V only when every preflight check passes: plain Ctrl+V, non-injected input, no menu mode, foreground is an Explorer shell view (`DirectUIHWND`/`SysListView32` under `SHELLDLL_DefView` in `explorer.exe`), clipboard is a supported local NTFS copy list, and the active folder resolves through Shell COM on a dedicated STA worker to a valid trusted destination. Otherwise let Explorer paste natively.
- [x] Swallow only the taken-over V keydown, its repeats and key-up; queue the paste on the Tauri main thread. Clear the swallow state when the foreground leaves the Explorer frame or QuickCopy's own window takes focus (WebView2 suppresses the process's low-level hook while focused).
- [x] Context-menu copy: Explorer launches `--copy "%1"` once per selected item. Collect per-item launches into one selection with a quiet period, stage supported items as `CF_HDROP` with `DROPEFFECT_COPY`, report partial or unsupported selections with a notice, and leave the clipboard untouched when nothing is supported.
- [x] Context-menu paste: `--paste "%1"` and `--paste "%V"` paste the clipboard into the clicked folder. Reject cut/link clipboards, non-file clipboards and invalid destinations with notices; run supported items and report pre-skips for mixed clipboards.
- [x] Windows 11 compact menu: native `IExplorerCommand` COM DLL plus sparse package manifest for `*`, `Directory` and `Directory\Background`. A file shows **Copy with QuickCopy**, a folder shows the **QuickCopy** flyout with copy and paste, and a folder background shows **Paste with QuickCopy**. `desktop/context-menu/install.ps1` builds, copies and registers the package; Developer Mode loose registration works without admin, and the signed sparse MSIX path is documented for machines without Developer Mode.
- [x] Window lifecycle: hidden by default; show only for a paste job or a notice. Close hides the window, cancelling an active job and hiding once workers settle. A completed paste hides the window and opens the destination in Explorer with the pasted top-level items selected; cancelled, failed or partial jobs keep the summary visible. Tray icon: left-click shows; menu has Show QuickCopy, Verify copies (SHA-256), Save a report and Exit. Exit cancels and waits for the active job. Eight workers by default; verification and reports default off.
- [x] Popup UI: destination, collapsible item list, skip policy, scanning/progress/speed graph/counters, Cancel, and a result with committed/transferred bytes, skips, failures, report path and collapsible skipped paths. Folder jobs show files/s; the graph clips a dominant large-file spike and reports the real peak. Poll the snapshot about 10 times a second while running and every 800 ms when idle.
- [x] Reduce per-file overhead for many-small-file copies: cache validated parent directory IDs per worker, use attribute-only source and conflict checks, reuse temp-file metadata from the ownership check, and cache free-space readings with a 2 GiB margin. A warm 4-worker CLI copy of a 29,035-file portfolio dropped from 33.6 s to 24.8 s.
- [x] Smoke-test: real Explorer Ctrl+C → Ctrl+V takeover (including effect 5), repeat paste with skips, held/repeat V, text/cut/mixed/busy/address-bar fallbacks, context-menu copy/paste for single and multi-select with spaces, partial and all-unsupported notices, cut and bad-destination notices, 100-item collector, autostart Run key, Windows 11 compact-menu file/folder/background commands, auto-close and Explorer highlight for single-file, multi-file and folder pastes, tray toggles, report output, close-during-job cancel and hide, tray Exit during an active job, and release CLI copy/paste with registry commands.
- [ ] Test with a physical keyboard on a clean standard-user account (release builds ignore injected input by design), including Explorer tabs, desktop paste and high-DPI multi-monitor layouts.
- [ ] Compare resource use, speed and responsiveness against the CLI using the Phase 3 protocol.

**Done when:** the background helper, context-menu verbs, fallbacks, notices, tray controls and cancellation behave as above, and the remaining clean-account and physical-input checks pass.

## Phase 5 — Release checks and optional installer

- [ ] Run the full Windows suite on a fresh standard-user account. Test interrupted-job recovery using disposable fixtures. Confirm the app never auto-deletes unidentified temps or modifies unrelated files.
- [ ] Review locked dependencies and advisories, Windows manifest, Tauri permissions, report privacy and the user-facing list of supported filesystems and metadata. Document test results and remaining limits.
- [ ] Package and release Windows installers: NSIS and MSI bundles are configured and built/attached to GitHub Releases by the tag-triggered workflow. Verify install, launch, upgrade and uninstall on a clean Windows test system and confirm user files survive uninstall; the signed compact-menu package and Store MSIX are deferred.

**Release gate:** no unresolved overwrite, source modification, path escape, silent data loss or false-success defect. Document any untested scenario and keep it outside the supported scope.

## Schedule and deferred work

Planning ranges assume five half-days per week and are cumulative from the start. Revisit them after Phase 1.

| Milestone | Estimated elapsed time |
|---|---|
| Reduced CLI prototype and first safety tests | 3–5 weeks |
| Tested directory engine, concurrency and desktop UI | 8–12 weeks |
| With installer and packaging checks | 9–15 weeks |

**Later decisions:** overwrite and keep-both policies, job queues, drag and drop, in-file pause/resume, removable and network drives, cloud placeholders, shared untrusted trees and deeper Explorer integration such as COM context-menu handlers for more than 100 selected items. Each needs its own safety rules and Windows tests before inclusion.
