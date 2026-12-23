# QuickCopy baseline — 23 December 2026

**Four workers reduced the 5,000-file median from 26.15 s to 4.36 s** after the path-check optimizations. Robocopy `/MT:16` remains faster on this workload. The short large-file runs are sensitive to filesystem caching.

## Follow-up: parallel copy on D: → D:

Five fresh, validated release CLI runs per dataset using `--workers 4` and the original fixture generator. Every output passed the manifest comparison. Earlier QuickCopy and Robocopy figures below are historical measurements from the same machine. The improvement includes both the path changes and parallel execution.

| Dataset | First (s) | Median (s) | Range (s) | Original CLI median (s) |
|---|---:|---:|---:|---:|
| Small | 4.3581 | 4.3581 | 4.2495–4.7014 | 26.1509 |
| Mixed | 0.4033 | 0.4064 | 0.4033–0.4894 | 1.7461 |
| Large | 0.2116 | 0.1029 | 0.0710–0.2116 | 0.1204 |

### Picking a worker count

On the [300-file diagnostic](./scripts/profile.ps1), path validation and pre-commit checks originally accounted for roughly 700 ms of the 1.1 s warm runs. Querying directory attributes directly and reusing the open source handle for identity reduced those checks to about 250 ms. First-run source opens took substantially longer; the cause has not been isolated.

The updated CLI ran the diagnostic with one warmup per setting, followed by five rounds in rotated order. Each round copied 300 files (1–50 KiB) in 10 directories. All 9,000 file contents matched their expected hashes. These are internal job times with `--profile`, excluding process startup and external validation.

| Workers | Median (ms) | Range (ms) |
|---:|---:|---:|
| 1 | 594.81 | 575.74–656.37 |
| 2 | 323.42 | 314.26–378.28 |
| 4 | 232.31 | 228.97–319.55 |
| 8 | 241.50 | 222.23–260.02 |
| 16 | 222.41 | 214.99–294.74 |

Four workers finished within 5% of the fastest median. Try that setting on similar SSD workloads. The default stays at one until larger resource and responsiveness tests are complete.

## Original single-worker baseline (seconds)

Five runs per case, lower is better. The median and range include the first run. The first run is listed separately for context; no cache flush was performed.

| Dataset | Tool | First | Median | Range |
|---|---|---:|---:|---:|
| Small | QuickCopy | 25.7589 | 26.1509 | 24.8088–26.6571 |
| Small | Robocopy | 3.7055 | 3.7055 | 3.6088–3.7652 |
| Small | Robocopy `/MT:16` | 1.2965 | 1.1361 | 1.1202–1.2965 |
| Large | QuickCopy | 0.1963 | 0.1204 | 0.1093–0.1963 |
| Large | Robocopy | 0.1721 | 0.1245 | 0.1102–0.1721 |
| Large | Robocopy `/MT:16` | 0.1061 | 0.0959 | 0.0856–0.1061 |
| Mixed | QuickCopy | 1.8958 | 1.7461 | 1.6933–1.9290 |
| Mixed | Robocopy | 0.4049 | 0.4049 | 0.3862–0.4109 |
| Mixed | Robocopy `/MT:16` | 0.1659 | 0.1421 | 0.1363–0.1659 |

## Conditions and limits

- Windows 11, one local NTFS volume on an NVMe SSD. No change to Defender settings. No Explorer or C: → D: measurements yet. CPU, memory, Defender activity and cancellation latency were not profiled.
- [Harness](./examples/baseline.rs), seed `20261223`. Small: 5,000 files of 1–50 KiB. Large: two 128 MiB files. Mixed: 500 small files, two 16 MiB files, one zero-byte file and an empty directory.
- Release CLI, single worker, `--verify` off, captured terminal output. Robocopy used `/E /COPY:DAT /XJ /R:0 /W:0 /NP /NFL /NDL`, with and without `/MT:16`. QuickCopy also stages, checks paths and commits each file separately. These tools have different safety policies.
- Tool order rotated per round. Each process copied to an empty folder. All **45 outputs** matched expected relative paths, file lengths, SHA-256 hashes, file attributes and modification times. Validation and fixture cleanup were excluded from timings.
- The original harness timed out during the fifth small-file round. Its CSV retained 14 validated results. The remaining small-file run used regenerated data from the same seed; large and mixed ran separately. The CLI was rebuilt with terminal-only speed reporting for the resumed runs. Captured output disables that reporting.

## Real-world follow-up: portfolio tree

`D:\Web Dev\portfolio` (29,035 files, 3,070 folders, 1.39 GB; 21,840 files under 4 KB and 11 files of 16 MB or more) was copied on the same machine with the release CLI and desktop app.

| Run | Workers | Elapsed |
|---|---:|---:|
| CLI before per-file optimizations (warm) | 4 | 33.6 s |
| CLI after per-file optimizations (warm) | 4 | 24.8 s |
| CLI after optimizations (warm) | 8 | 22.8 s |
| CLI after optimizations (warm) | 16 | 22.6 s |
| Release desktop app (warm) | 4 | 30–34 s |
| CLI with `--verify` (warm, before optimizations) | 4 | 157.5 s |

The tree is dominated by per-file metadata and commit work rather than sequential throughput: the small-file phase runs at a few MB/s to ~15 MB/s, while the large files at the end produce the high-MB/s spike. Cold first runs and Defender scanning can make the same copy several times slower. The UI now shows files/s for folder jobs and clips a dominant spike in the graph while reporting the real peak.

## Tool comparison on D:\Web Dev folders

A follow-up compared QuickCopy (release CLI), the native Windows shell copy engine (`SHFileOperationW`, `FO_COPY`, silent), and Robocopy (`/E /COPY:DAT /XJ /R:0 /W:0 /NP /NFL /NDL /MT:16`). TeraCopy 4.0.5 was not installed; a user-scope `winget` install was not available and a machine install requires administrator rights, so it is not included.

| Dataset | Files | Folders | Size |
|---|---:|---:|---:|
| `D:\Web Dev\portfolio` | 29,035 | 3,070 | 1.39 GB |
| `D:\Web Dev\cohort-2026\test-markdown` | 21,967 | 2,189 | 848 MB |
| `D:\Web Dev\cohort-2026` | 69,539 | 7,938 | 1.54 GB |
| `D:\Web Dev\cohort-2026\small projects` (fresh) | 21,634 | 2,980 | 416 MB |
| `D:\Web Dev\cohort-2026\Gen-AI` (fresh) | 16,983 | 1,600 | 136 MB |

"Cold-ish" means a 16 GB non-sparse filler file was read sequentially immediately before the run to evict cached source data. This is an approximation: the machine has 15.2 GB RAM, the session is not elevated, and purging the standby list with `NtSetSystemInformation` failed with `STATUS_PRIVILEGE_NOT_HELD`. "Warm" means a run after the source had already been read. Outputs matched source file counts and total bytes; full hashing was not repeated for every run.

| Dataset | Tool | Warm | Cold-ish |
|---|---|---:|---:|
| portfolio | QuickCopy 4 workers (new build) | 23.9 s | 59.9 s (single run) |
| portfolio | QuickCopy 4 workers (before optimizations) | 24.8–31.1 s | 118.8 s |
| portfolio | Native Windows shell copy | 378.6 s | 446.8 s |
| portfolio | Robocopy `/MT:16` | 8.7 s | 9.7 s |
| test-markdown | QuickCopy 4 workers (new build) | 17.3 s (first 83.7 s) | 83.7 s (first run) |
| test-markdown | QuickCopy 4 workers (before optimizations) | 63.3 s (first 82.1 s) | 82.1 s (first run) |
| test-markdown | Native Windows shell copy | 203.5 s | — |
| test-markdown | Robocopy `/MT:16` | 6.0 s | 6.6 s |
| cohort-2026 | QuickCopy 4 workers (before optimizations) | 71.3 s | 276.9 s |
| cohort-2026 | Robocopy `/MT:16` | 29.3 s | 24.4 s |
| small projects (fresh) | QuickCopy 4 workers (new build) | 17.0 s (first 70.1 s) | 70.1 s (first run) |
| small projects (fresh) | QuickCopy 8 workers (new build) | 49.8 s (single noisy run) | — |
| small projects (fresh) | Native Windows shell copy | 215.9 s | — |
| small projects (fresh) | Robocopy `/MT:16` | 6.0 s | 6.1 s |
| Gen-AI (fresh) | QuickCopy 4 workers (new build) | 14.3 s (first 55.2 s) | 55.2 s (first run) |
| Gen-AI (fresh) | QuickCopy 8 workers (new build) | 24.4 s (single noisy run) | — |
| Gen-AI (fresh) | Native Windows shell copy | 128.2 s | — |
| Gen-AI (fresh) | Robocopy `/MT:16` | 4.7 s | 4.9 s |

Observations:

- The new QuickCopy build (streams on the guard handle, handle-based commit, optimized `create_dirs`, combined metadata/ID calls) improved warm test-markdown from 63.3 s to 17.3 s and delivered 17.0 s on fresh small projects and 14.3 s on fresh Gen-AI. Portfolio improved modestly to 23.9 s; its warm runs are dominated by `CopyFileExW` and per-file checks.
- Robocopy `/MT:16` remains the fastest on these many-small-file trees (4.7–8.7 s warm on the 17k–29k file folders; 24–29 s on cohort-2026), but it is a bulk copy tool: it writes directly to the destination, can overwrite changed files, and does not provide QuickCopy's staging, never-replace, identity and commit checks.
- The native Windows shell copy is the slowest by a wide margin (128–379 s warm on the 17k–29k file folders). On the fresh folders QuickCopy is about 9–13x faster than native copy (small projects 17.0 s vs 215.9 s; Gen-AI 14.3 s vs 128.2 s) and about 2.9–3.1x slower than Robocopy (17.0 s vs 6.0 s; 14.3 s vs 4.7 s).
- Eight workers was slower than four in the fresh-folder runs before the queue/collector refactor (small projects 49.8 s, Gen-AI 24.4 s). After the refactor, eight workers is consistently faster than four; see the worker sweep below.
- Cold-ish runs still hurt QuickCopy far more than Robocopy (portfolio 59.9 s vs 23.9 s; test-markdown 83.7 s vs 17.3 s; fresh folders 55–70 s first runs vs 14–17 s warm), mostly in source opens and metadata checks. Robocopy stayed near 5–10 s on the 17k–29k file folders. The earlier 92 s portfolio run is consistent with a cold-ish run.
- Timings are single runs for the slow tools and vary with Defender and background load. Native copy was measured through `SHFileOperationW`, the shell copy engine Explorer uses, not by automating the Explorer UI. TeraCopy remains untested on this machine.

### Worker sweep after queue/collector refactor

The first fresh-folder 8-worker runs were slower than 4 workers. After replacing the mutex-held receive queue with a `VecDeque` + `Condvar` work queue, moving result collection to a dedicated thread, sharing the parent-directory ID cache across workers, and making the reservation counter atomic, a rotated 3-round sweep on the fresh folders gave:

| Dataset | Workers | Median | Range |
|---|---:|---:|---:|
| small projects | 4 | 16.00 s | 15.97–16.14 s |
| small projects | 6 | 13.78 s | 13.67–14.95 s |
| small projects | 8 | 13.29 s | 13.28–13.30 s |
| small projects | 12 | 13.17 s | 12.87–16.69 s |
| Gen-AI | 4 | 12.43 s | 12.24–12.61 s |
| Gen-AI | 6 | 10.86 s | 10.75–10.97 s |
| Gen-AI | 8 | 10.40 s | 10.24–10.45 s |
| Gen-AI | 12 | 10.34 s | 10.31–10.61 s |

Eight workers is now consistently about 16-17% faster than four on both fresh folders; twelve adds no meaningful gain and had one outlier. The desktop default is now eight workers.

### `react-native-design` comparison (desktop default 8 workers)

`D:\Web Dev\mobile development\react-native-design` (31,560 files, 5,472 folders, 350 MB; max path 234) was copied with the new 8-worker default, Robocopy `/MT:16`, and the native shell copy:

| Tool | Warm | Cold-ish / first |
|---|---:|---:|
| QuickCopy 8 workers | 20.5-21.2 s (median 20.8 s) | 49.6 s (first run 58.7 s) |
| QuickCopy 4 workers | 24.9 s | 84.3 s |
| Native Windows shell copy | 398.7 s | — |
| Robocopy `/MT:16` | 8.0 s | 8.5 s |
| TeraCopy | not installed | not installed |

QuickCopy 8 workers is about 19x faster than native copy and about 2.6x slower than Robocopy on this folder. Eight workers is about 16% faster than four warm and about 41% faster cold-ish (49.6 s vs 84.3 s). Outputs matched file count and main-stream bytes exactly.

### Cold-ish comparison: innit (8 workers) and navigation (4 workers)

Two cold-ish runs per tool, with the 16 GB filler read before every run:

| Dataset | Tool | Cold-ish runs | Average |
|---|---|---:|---:|
| `react-native-innit` (31,484 files, 5,451 folders, 350 MB) | QuickCopy 8 workers | 60.6 s, 50.2 s | 55.4 s |
| `react-native-innit` | Robocopy `/MT:16` | 8.8 s, 8.4 s | 8.6 s |
| `react-navigation` (24,574 files, 4,171 folders, 272 MB) | QuickCopy 4 workers | 80.3 s, 61.4 s | 70.8 s |
| `react-navigation` | Robocopy `/MT:16` | 6.5 s, 6.7 s | 6.6 s |

Robocopy is about 6.4x faster on `react-native-innit` and about 10.7x faster on `react-navigation` under cold-ish conditions. QuickCopy's cold-ish cost is dominated by source opens, metadata checks and Defender scanning; warm-cache improvements do not close this gap. Outputs matched file counts and main-stream bytes exactly.

### 500,000-file stress test and resource use

`D:\Web Dev\qc-500k\src` (500 folders x 1,000 files of 1 KB; 500,000 files, 512 MB) was copied with the release CLI, 8 workers:

| Run | Wall | Peak working set | Peak handles | CPU | Result |
|---|---:|---:|---:|---:|---|
| First copy | 459.2 s | 6.7 MB | 113 | 1,121.5 s | 500,000 copied, 0 skipped, 0 failed |
| All-skipped repeat | 147.4 s | 5.2 MB | 60 | 249.2 s | 0 copied, 500,000 skipped, 0 failed |

- Throughput: about 1,089 files/s on the first copy and 3,391 files/s on the all-skipped repeat.
- Cancellation during copying (desktop app, 500k tree): 0.24 s from Cancel to Cancelled; 447 files committed, 0 `.fcpart` leftovers. Cancellation during scanning: 0.07 s.
- Many-locked-file test (10,000 files, 1,000 held with `FileShare.None`): 9,000 copied, 1,000 skipped as locked, 0 failures, 5.6 s.
- Desktop vs CLI on `react-native-design` (31,560 files, 350 MB): CLI 8 workers warm 20.8 s; desktop app warm 27.8 s, peak working set 33.2 MB, 369 handles. The desktop app is slower and heavier because of Tauri/WebView2 and UI polling; a cold-ish desktop run was 71.1 s vs CLI cold-ish 49.6 s (not cache-controlled).
- Phase 2 edge cases: inherited destination permissions passed (destination file inherited the destination folder's `Everyone:(I)(R)` ACE, not the source ACL); native symbolic link passed (target copied, symlink skipped as reparse point). Actual EFS encryption is not supported on this system (`cipher /e` returned "The request is not supported"), so EFS remains attribute-level tested only.
- Phase 5 review: `cargo audit` found no vulnerabilities in the root lockfile; the desktop lockfile has three unmaintained warnings (`zbus_names`, `zvariant`, `zvariant_derive`) from Tauri's Linux D-Bus stack, with no fixed upgrade and no Windows runtime use. Tauri permissions remain limited to `snapshot` and `cancel`, CSP is restrictive, reports are local and capped. Installer packaging remains optional and not built (`bundle.active` is false).

## Next measurements

Measure peak memory, handles, CPU and cancellation latency with larger trees. Repeat on C: → D: when the source volume has adequate headroom. Explorer comparisons and sustained large-file throughput are still open.
