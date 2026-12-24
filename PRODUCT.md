# QuickCopy

<!-- impeccable:product-schema 1 -->

## Platform

web

The interface runs inside a hidden Windows desktop helper window (Tauri v2 + WebView2). The command-line app remains available separately.

## Users and job

Prioritize everyday copying in File Explorer. A Windows user copies files with Ctrl+C or **Copy with QuickCopy**, then pastes into a trusted folder with Ctrl+V or **Paste with QuickCopy**. The commands appear in the Windows 11 compact right-click menu and in the classic **Show more options** menu. QuickCopy stays hidden while idle and only appears when a paste job starts or a notice needs attention. Show live speed history, progress and cancellation while working, then explain the result, report path and any skipped or unsupported items. When a paste completes, close the window and open the destination in Explorer with the pasted top-level items selected; keep cancelled, failed or partial summaries visible.

## Stack

Tauri v2 with bundled local web assets over the same Rust engine as the CLI. A low-level keyboard hook and clipboard listener handle Explorer shortcuts; Shell COM resolves the active folder on a dedicated STA worker. Distributed as Windows x64 NSIS (per-user) and MSI (per-machine) installers from GitHub Releases; the signed compact-menu package and Microsoft Store MSIX are deferred.

## Constraints

Use standard privileges and trusted fixed local NTFS folders. Skip existing files and never replace them. Top-level files keep their names; top-level folders merge into existing folders. New files inherit destination permissions. Cut/move, link-only, non-file and unsupported clipboards keep Explorer's native paste. The helper starts hidden at Windows sign-in by default. Parallel transfers (eight workers by default), verification and local reports are optional via the tray. Cancellation leaves committed files in place. Never promise a verified match for a skip.
