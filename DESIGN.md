# QuickCopy desktop

Use the [popup window](./desktop/ui/index.html) and [stylesheet](./desktop/ui/style.css) as the reference for this Windows background helper. The window stays hidden until a paste job starts or a notice needs attention; it is not a destination picker.

## Layout and interaction

Start at 640 × 640 logical pixels with a minimum of 480 × 380. Keep the native title bar and a compact single-column layout that fits the default window without scrolling; long item, notice and skip lists scroll inside their own boxes. Cap the content width at 760 pixels.

The window has three states:

- **Idle** (tray Show): a short explanation of Ctrl+C/Ctrl+V, the context-menu verbs and the tray toggles.
- **Notice**: an error or warning card with a title, message and optional list of skipped paths. Errors use a red border and heading; warnings use amber.
- **Job**: a route card with the destination, a collapsible item list and the skip/permission policy; a monitor card with the phase, progress text, progress bar, speed reading, files/s for folder jobs, 30-second speed graph, counters (Copied, Skipped, File failures, Elapsed, Time left) and Cancel; then a result block with committed/transferred totals, failure or warning text, a selectable local report path and a collapsible list of skipped paths.

The window polls the snapshot about 10 times a second while a job runs and every 800 ms when idle. Cancel stays in the same place and becomes disabled while cancelling. Closing hides the window; closing during an active job cancels it and hides once workers settle. A completed paste hides the window automatically and opens the destination in Explorer with the pasted top-level items selected; cancelled, failed or partial jobs keep the summary visible. The tray menu holds **Show QuickCopy**, **Verify copies (SHA-256)**, **Save a report** and **Exit**; left-clicking the tray icon shows the window.

## Visual rules

Use Segoe UI Variable Text or Segoe UI, with tabular numerals for changing values. Body text is 14 px, annotations 12.5–13 px, group headings 16 px, the speed reading 19 px and the title 21 px. Use dark blue text on white over a pale blue background (`#f2f6fc`). Reserve cobalt (`#1559ce`) for progress, focus and the transfer trace, green for completion, amber for warnings and red for errors or cancellation controls. Pair status colors with text.

Render the trace from real aggregate byte deltas, with a dynamic vertical range and a 30-second rolling window. When one large-file spike would flatten the small-file phase, scale to the 90th percentile, clip the spike at the top and report the real peak in the label. Leave the grid empty before the first sample and show a short message when the job finishes in one sample. Avoid motion beyond real data updates and short button feedback.

## Assets

The two-chevron mark is an original inline SVG in the HTML. [scripts/icon.ps1](./scripts/icon.ps1) draws the matching multi-size Windows executable icon at `desktop/icons/icon.ico`. No remote images, fonts or scripts.
