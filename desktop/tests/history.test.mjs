import {test} from "node:test";
import assert from "node:assert/strict";
import {History, graphScale, percent} from "../ui/history.js";

test("history uses transferred bytes, tolerates duplicate snapshots and is bounded", () => {
  const h = new History();
  h.observe({scanning: true, elapsed: 1});
  assert.equal(h.points.length, 0);
  for (let i = 1; i <= 1000; i++) {
    const snapshot = {elapsed: i / 10, scanned: 2000, transferred: i * 1e6, processed: i};
    h.observe(snapshot);
    h.observe(snapshot);
  }
  assert.ok(Math.abs(h.rate - 10) < 0.001);
  assert.ok(Math.abs(h.eta - 100) < 0.001);
  assert.ok(h.points.length <= 301);
  assert.ok(h.points[0].t >= 70);
});

test("estimated single-file progress stays under 100 until completion", () => {
  const h = new History();
  const file = {scanned: 1, estimate: 4e6, transferred: 1e6, elapsed: 1};
  h.observe(file);
  assert.equal(h.eta, 3);
  assert.equal(percent(file), 25);
  assert.equal(percent({...file, transferred: 6e6}), 99);
  assert.equal(percent({...file, finish: {status: "Completed"}}), 100);
});

test("empty, skipped and cancelled transfers have no infinite ETA", () => {
  for (const scanned of [0, 1, 100]) {
    const h = new History();
    const job = {scanned, processed: scanned, transferred: 0, elapsed: 1, estimate: 0};
    h.observe(job);
    assert.equal(h.eta, null);
    assert.equal(h.rate, 0);
    assert.ok(percent(job) < 100);
    assert.equal(percent({...job, finish: {status: "Completed"}}), 100);
    h.observe({...job, elapsed: 2, cancelling: true});
    assert.equal(h.eta, null);
  }
});

test("graph scale clips a single large-file spike without hiding the plateau", () => {
  const points = Array.from({length: 100}, (_, i) => ({
    t: i / 10,
    rate: i === 99 ? 200 : 10 + (i % 5),
  }));
  const scale = graphScale(points);
  assert.equal(scale.clipped, true);
  assert.equal(scale.peak, 200);
  assert.equal(scale.top, 20);
  assert.ok(scale.top < scale.peak);
});

test("graph scale keeps a uniform trace and ignores empty or zero traces", () => {
  assert.deepEqual(graphScale([]), {top: 0, peak: 0, clipped: false});
  assert.deepEqual(graphScale([{t: 0, rate: 0}]), {top: 0, peak: 0, clipped: false});
  const uniform = Array.from({length: 50}, (_, i) => ({t: i / 10, rate: 40 + (i % 3)}));
  const scale = graphScale(uniform);
  assert.equal(scale.clipped, false);
  assert.ok(scale.top >= scale.peak);
});
