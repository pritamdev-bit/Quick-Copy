// Native timestamps keep a throttled or hidden window from inflating the rate.
export class History {
  points = [];
  rate = 0;
  eta = null;
  last = null;
  throughput = 0;

  observe(job) {
    if (job.scanning) return;
    const t = job.elapsed;
    const last = this.last;
    const dt = t - (last?.elapsed ?? 0);
    if (dt <= 0) return;
    const bytes = job.transferred - (last?.transferred ?? 0);
    const alpha = last ? 1 - Math.exp(-dt / 0.65) : 1;
    this.rate += alpha * (bytes / dt / 1e6 - this.rate);
    this.points.push({ t, rate: this.rate });
    while (this.points.length > 301 || this.points[0].t < t - 30) this.points.shift();
    // For a tree, estimate by the pace of completed entries, including skips.
    const single = job.scanned === 1 && job.estimate > 0;
    const work = single ? bytes : job.processed - (last?.processed ?? 0);
    const remaining = single ? job.estimate - job.transferred : job.scanned - job.processed;
    // Warm up with a cumulative average to avoid extrapolating a first burst.
    const smoothing = 1 - Math.exp(-dt / 3);
    if (t <= 3 || !last) {
      this.throughput = (single ? job.transferred : job.processed) / t;
    } else {
      this.throughput += smoothing * (work / dt - this.throughput);
    }
    this.eta = remaining > 0 && this.throughput > 0 && !job.cancelling && !job.finish
      ? remaining / this.throughput : null;
    this.last = job;
  }
}

export function percent(job) {
  if (job.finish?.status === "Completed") return 100;
  if (job.scanning || !job.scanned) return 0;
  const ratio = job.scanned === 1 && job.estimate
    ? job.transferred / job.estimate : job.processed / job.scanned;
  return Math.min(99, Math.floor(100 * ratio));
}

// Pick a readable vertical scale for the speed graph. A single large-file
// spike should not flatten the small-file phase into the baseline: when the
// peak is far above the 90th percentile, clip the spike at the top and report
// the real peak in the label.
export function graphScale(points) {
  if (!points.length) return {top: 0, peak: 0, clipped: false};
  const rates = points.map(point => point.rate).sort((a, b) => a - b);
  const peak = rates.at(-1);
  if (!(peak > 0)) return {top: 0, peak: 0, clipped: false};
  const p90 = rates[Math.floor((rates.length - 1) * 0.9)];
  const robust = Math.max(p90 * 1.25, 0.01);
  const clipped = peak > robust * 1.5;
  const target = clipped ? Math.max(robust, peak / 10) : peak;
  const step = 10 ** Math.floor(Math.log10(target));
  const top = Number((Math.ceil(target / step) * step).toPrecision(12));
  return {top, peak, clipped};
}
