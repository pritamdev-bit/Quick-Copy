import { History, graphScale, percent } from "./history.js";

const $ = id => document.getElementById(id);
const invoke = window.__TAURI__?.core.invoke;
const count = n => n.toLocaleString();
const bytes = n => {
  const unit = Math.min(4, Math.floor(Math.log10(Math.max(1, n)) / 3));
  return `${(n / 1000 ** unit).toFixed(unit ? 2 : 0)} ${["B", "KB", "MB", "GB", "TB"][unit]}`;
};
const clock = seconds => {
  if (seconds == null || !Number.isFinite(seconds)) return "-";
  const min = Math.floor(seconds / 60);
  const pad = n => String(n).padStart(2, "0");
  return `${min >= 60 ? `${Math.floor(min / 60)}:` : ""}${pad(min % 60)}:${pad(Math.floor(seconds % 60))}`;
};
function message(id, text) {
  $(id).hidden = !text;
  $(id).textContent = text ?? "";
}

let view = {};
let history = new History();
let itemsJobId;
let timer;
let cancelRequest = false;
const running = () => !!view.job && !view.job.finish;

function fillList(element, entries) {
  element.replaceChildren(...entries.map(entry => {
    const li = document.createElement("li");
    const text = document.createElement("bdi");
    text.textContent = entry;
    li.append(text);
    return li;
  }));
}

function draw() {
  const canvas = $("graph");
  const width = canvas.clientWidth, height = canvas.clientHeight;
  if (!width || !height) return;
  const ratio = window.devicePixelRatio || 1;
  const ctx = canvas.getContext("2d");
  if (canvas.width !== Math.round(width * ratio) || canvas.height !== Math.round(height * ratio)) {
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
  }
  ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  ctx.clearRect(0, 0, width, height);
  const points = history.points;
  $("scale").textContent = "";
  if (!points.length || !view.job?.transferred) return;
  const { top, peak, clipped } = graphScale(points);
  if (!(top > 0)) return;
  const end = points.at(-1).t;
  const start = Math.max(points[0].t, end - 30);
  const span = Math.max(view.job.finish ? 0.001 : 1, end - start);
  const peakText = peak >= 10 ? Math.round(peak) : Number(peak.toFixed(2));
  $("scale").textContent = points.length < 2 ? ""
    : `Last ${Math.ceil(span)} s · 0-${count(top)} MB/s`
      + (clipped ? ` · peak ${count(peakText)} MB/s` : "");
  let x = 0, y = 0;
  ctx.beginPath();
  for (const point of points) {
    x = 3 + (point.t - start) * (width - 6) / span;
    y = height - 2 - (height - 6) * Math.min(point.rate, top) / top;
    ctx.lineTo(x, y);
  }
  ctx.lineWidth = 2.2;
  ctx.lineJoin = "round";
  ctx.strokeStyle = "#1559ce";
  ctx.stroke();
  ctx.lineTo(x, height);
  ctx.lineTo(3, height);
  ctx.fillStyle = "rgba(36,121,242,0.16)";
  ctx.fill();
  ctx.beginPath();
  ctx.arc(x, y, 3.5, 0, Math.PI * 2);
  ctx.fillStyle = "#1559ce";
  ctx.fill();
}

function renderNotice(notice) {
  $("notice").dataset.kind = notice.kind;
  $("noticeTitle").textContent = notice.title;
  $("noticeMessage").textContent = notice.message;
  const items = notice.items ?? [];
  $("noticeItems").hidden = !items.length;
  fillList($("noticeItems"), items);
}

function renderResult(job, finish) {
  $("totals").textContent = `${bytes(job.committed)} committed · ${bytes(job.transferred)} transferred`
    + (finish.status === "Cancelled" || finish.status === "Partial"
      ? ". Completed files remain in the destination." : "");
  message("failure", finish.error);
  message("warning", finish.warning);
  $("reportPath").hidden = !finish.report;
  // The engine uses extended local paths. Explorer accepts ordinary drive paths.
  const report = finish.report ?? "";
  $("reportPath").querySelector("bdi").textContent =
    report.startsWith("\\\\?\\") ? report.slice(4) : report;
  const list = $("skipList");
  const skipped = finish.skipped_paths ?? [];
  list.hidden = !skipped.length;
  list.open = false;
  list.querySelector("summary").textContent = skipped.length < job.skipped
    ? `First ${skipped.length} skipped paths` : "Skipped paths";
  fillList(list.querySelector("ol"), skipped);
  $("result").hidden = false;
}

function renderJob(job) {
  const destination = $("destination");
  destination.textContent = job.destination;
  destination.title = job.destination;

  const items = job.items ?? [];
  $("itemSummary").textContent = `${count(items.length)} item${items.length === 1 ? "" : "s"}`;
  if (job.id !== itemsJobId) {
    itemsJobId = job.id;
    fillList($("items"), items);
    $("itemList").open = items.length <= 3;
    $("result").hidden = true;
  }

  const finish = job.finish;
  const scanning = job.scanning && !finish;
  const cancelling = (job.cancelling || cancelRequest) && !finish;
  const phase = finish
    ? (finish.status === "Completed" && job.skipped ? "Completed with skips" : finish.status)
    : cancelling ? "Cancelling…" : scanning ? "Scanning…" : "Copying…";
  const phaseElement = $("phase");
  if (phaseElement.textContent !== phase) phaseElement.textContent = phase;
  phaseElement.dataset.status = finish?.status ?? "";

  const pct = percent(job);
  $("progressText").textContent = scanning
    ? `${count(job.scanned)} files found`
    : `${pct}% · ${count(job.processed)} of ${count(job.scanned)} files · Est. ${bytes(job.estimate)}`;
  $("progressText").title = "Estimated size excludes named streams. Folder progress counts processed files, including skips.";
  if (scanning) $("bar").removeAttribute("value");
  else $("bar").value = pct;

  $("rateLabel").textContent = finish ? "Average speed" : "Transfer speed";
  const rate = finish && job.elapsed > 0 ? job.transferred / job.elapsed / 1e6 : history.rate;
  $("rate").textContent = !scanning ? rate.toFixed(rate > 0 && rate < 1 ? 3 : 1) : "-";
  const filesRate = job.scanned > 1 && job.elapsed > 0
    ? (finish ? job.processed / job.elapsed : history.throughput) : null;
  $("filesRate").hidden = filesRate == null;
  if (filesRate != null) $("filesRateValue").textContent = count(Math.round(filesRate));
  message("waiting", scanning ? "Counting files."
    : finish && !job.transferred ? "No data transferred"
      : finish && history.points.length < 2 ? "Transfer finished in one sample" : "");
  for (const key of ["copied", "skipped", "failed"]) $(key).textContent = count(job[key]);
  $("elapsed").textContent = finish && job.elapsed < 1
    ? `${Math.round(job.elapsed * 1000)} ms` : clock(job.elapsed);
  $("eta").textContent = history.eta == null || history.eta > 864000 ? "-" : `~${clock(Math.ceil(history.eta))}`;

  const cancel = $("cancel");
  cancel.hidden = !!finish;
  cancel.disabled = cancelling;
  cancel.textContent = cancelling ? "Cancelling…" : "Cancel";

  if (finish) renderResult(job, finish);
  else $("result").hidden = true;
}

function render(next) {
  const job = next.job;
  const notice = next.notice;
  if (job?.id !== view.job?.id) history = new History();
  view = next;

  $("job").hidden = !job;
  $("notice").hidden = !notice || !!job;
  $("idle").hidden = !!notice || !!job;

  if (job) {
    history.observe(job);
    renderJob(job);
  } else if (notice) {
    renderNotice(notice);
  }
  draw();
}

function schedule() {
  clearTimeout(timer);
  if (!invoke) return;
  timer = setTimeout(refresh, running() ? 100 : 800);
}

async function refresh() {
  clearTimeout(timer);
  if (!invoke) return;
  try {
    // Always ask for the current view: another instance, the hook, or the tray
    // may have replaced the job while this window was hidden.
    const next = await invoke("snapshot", { id: null });
    message("alert", "");
    render(next);
  } catch (err) {
    message("alert", `Unable to read progress: ${err}`);
  }
  schedule();
}

async function requestCancel() {
  if (!running() || cancelRequest || !invoke) return;
  cancelRequest = true;
  renderJob(view.job);
  message("alert", "");
  try {
    await invoke("cancel", { id: view.job.id });
  } catch (err) {
    message("alert", String(err));
  } finally {
    cancelRequest = false;
    if (view.job) renderJob(view.job);
    refresh();
  }
}

$("cancel").onclick = requestCancel;
new ResizeObserver(draw).observe($("graph"));
window.addEventListener("focus", refresh);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) refresh();
});

if (invoke) {
  refresh();
} else {
  message("alert", "Open QuickCopy in the Windows desktop app to copy files.");
}
