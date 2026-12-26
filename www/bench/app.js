// @ts-check
"use strict";

// --- Decoding ---

/** Decode the ?d= query param into structured PR data. */
function decodePayload() {
  const raw = new URLSearchParams(window.location.search).get("d");
  if (!raw) return null;
  try {
    // base64url -> standard base64
    let b64 = raw.replace(/-/g, "+").replace(/_/g, "/");
    // Ensure padding is present (defensive)
    const pad = (4 - (b64.length % 4)) % 4;
    b64 += "=".repeat(pad);
    const json = atob(b64);
    return JSON.parse(json);
  } catch (e) {
    console.error("Failed to decode payload:", e);
    return null;
  }
}

/** Decode an inner base64 CSV blob into rows. */
function decodeCsv(b64) {
  const text = atob(b64);
  const lines = text.trim().split("\n");
  const header = lines[0].split(",");
  const rows = lines.slice(1).map((l) => l.split(","));
  return { header, rows };
}

// --- Baseline fetching ---

/** Map bench key to baseline CSV path (relative to site root). */
function baselinePath(bench, runner, machine, arch) {
  const slug = bench.replace(/-/g, "_") + "_standalone";
  return `data/${runner}/nanvix_bench_${slug}_${machine}_${arch}.csv`;
}

async function fetchBaseline(bench, runner, machine, arch) {
  const path = baselinePath(bench, runner, machine, arch);
  try {
    const resp = await fetch(path);
    if (!resp.ok) return null;
    const text = await resp.text();
    const lines = text.trim().split("\n");
    const header = lines[0].split(",");
    const rows = lines.slice(1).map((l) => l.split(","));
    return { header, rows };
  } catch {
    return null;
  }
}

// --- Chart rendering ---

const SHORT_SHA = 7;
const MAX_BASELINE_COMMITS = 50;

/** Signed percentage delta of val vs base (e.g. "+8.0%"), or "n/a". */
function formatDelta(val, base) {
  if (base == null || val == null || base === 0 || Number.isNaN(val) || Number.isNaN(base)) return "n/a";
  const pct = (val / base) * 100 - 100;
  const sign = pct >= 0 ? "+" : "\u2212";
  return `${sign}${Math.abs(pct).toFixed(1)}%`;
}

/**
 * Tooltip callbacks for a stacked percentile chart (p50, p95−p50, p99−p95).
 * Reports each series' *absolute* percentile plus its delta vs the previous
 * bar (for the PR bar, the previous bar is the dev baseline tip).
 */
function percentileTooltip(abs) {
  const names = ["p50", "p95", "p99"];
  return {
    callbacks: {
      label(ctx) {
        const i = ctx.dataIndex;
        const di = ctx.datasetIndex;
        const a = abs(i);
        if (!a || a[di] == null) return "";
        const prev = i > 0 ? abs(i - 1) : null;
        const p = prev ? prev[di] : null;
        const d = p != null ? ` (${formatDelta(a[di], p)} vs prev)` : "";
        return `${names[di]}: ${a[di].toLocaleString()} \u03bcs${d}`;
      },
    },
  };
}

/** Reconstruct absolute [p50, p95, p99] at bar index i from the stacked
 * arrays, or null when the bar has no value. */
function makeAbs(p50Data, p95Delta, p99Delta) {
  return (i) => {
    const p50 = p50Data[i];
    if (p50 == null) return null;
    return [p50, p50 + p95Delta[i], p50 + p95Delta[i] + p99Delta[i]];
  };
}

/** Per-dataset [base, highlight] bar colors for the p50 / p95 / p99 stack. */
const BAR_COLORS = [
  ["#00adb5", "#00ffd5"],
  ["#e2b93d", "#ffe066"],
  ["#e94560", "#ff6b81"],
];

/** Highlight bar `idx` as the target: recolor bars and refresh the side
 * table. Columns are always target | prior | Δ | dev | Δ, where prior is
 * the preceding bar and dev is the dev tip (`devIdx`). Both are always shown
 * for consistency (prior is "—" at the first bar; dev reads 0% at the tip). */
function selectBar(chart, labels, table, abs, devIdx, idx) {
  if (idx < 0 || idx >= labels.length) return;
  chart.data.datasets.forEach((ds, d) => {
    ds.backgroundColor = labels.map((_, i) =>
      i === idx ? BAR_COLORS[d][1] : BAR_COLORS[d][0]
    );
  });
  chart.update("none");

  const target = abs(idx);
  const caption = target ? `target: ${labels[idx]}` : "";
  const priorIdx = idx - 1;
  const baselines = [
    { name: "prior", vals: priorIdx >= 0 ? abs(priorIdx) : null },
    { name: "dev", vals: devIdx >= 0 ? abs(devIdx) : null },
  ];
  renderDeltaTable(table, caption, target, baselines);
}

let chartInstances = [];

function destroyCharts() {
  for (const c of chartInstances) c.destroy();
  chartInstances = [];
  document.getElementById("charts").innerHTML = "";
}

/** Create a chart container with optional title, append to #charts.
 * Returns { canvas, table }: `table` is the side panel. The chart occupies
 * ~2/3 of the row width and the table the remaining ~1/3. */
function createCanvas(title) {
  const container = document.createElement("div");
  container.className = "chart-container";
  if (title) {
    const h = document.createElement("h2");
    h.textContent = title;
    container.appendChild(h);
  }
  const body = document.createElement("div");
  body.className = "chart-body";

  const chartWrap = document.createElement("div");
  chartWrap.className = "chart-canvas";
  const canvas = document.createElement("canvas");
  chartWrap.appendChild(canvas);

  const table = document.createElement("div");
  table.className = "chart-table";

  body.appendChild(chartWrap);
  body.appendChild(table);

  container.appendChild(body);
  document.getElementById("charts").appendChild(container);
  return { canvas, table };
}

/** Render a comparison table into a side panel, captioned with `caption`.
 * `target` is [p50,p95,p99] (or null). `baselines` is an ordered list of
 * { name, vals } rendered target-first as: target | name | Δ | name | Δ ...
 * A null value renders as "—". */
function renderDeltaTable(el, caption, target, baselines) {
  el.innerHTML = "";
  if (caption) {
    const cap = document.createElement("div");
    cap.className = "chart-target";
    cap.textContent = caption;
    el.appendChild(cap);
  }
  const names = ["p50", "p95", "p99"];
  const fmt = (v) => (v == null || Number.isNaN(v) ? "\u2014" : v.toLocaleString());
  const deltaCell = (t, b) => {
    const d = formatDelta(t, b);
    const neutral = d === "n/a" || d === "+0.0%" || d === "\u22120.0%";
    const cls = neutral ? "" : d.startsWith("+") ? "delta-up" : "delta-down";
    return `<td class="${cls}">${d}</td>`;
  };

  const table = document.createElement("table");
  table.className = "bench-table";

  // Header: target then each baseline (value + Δ).
  let head = "<th></th><th>target</th>";
  for (const b of baselines) head += `<th>${b.name}</th><th>\u0394</th>`;
  const thead = document.createElement("thead");
  const htr = document.createElement("tr");
  htr.innerHTML = head;
  thead.appendChild(htr);
  table.appendChild(thead);

  const tbody = document.createElement("tbody");
  names.forEach((name, i) => {
    const t = target ? target[i] : null;
    let row = `<th>${name}</th><td>${fmt(t)}</td>`;
    for (const b of baselines) {
      const bv = b.vals ? b.vals[i] : null;
      row += `<td>${fmt(bv)}</td>` + deltaCell(t, bv);
    }
    const tr = document.createElement("tr");
    tr.innerHTML = row;
    tbody.appendChild(tr);
  });
  table.appendChild(tbody);
  el.appendChild(table);
}

/** Render an operation table (operation, samples, p50, p95, p99) for the
 * target series: PR values when present, else the latest baseline commit. */
function renderOperationTable(el, ops, srcByOp) {
  const table = document.createElement("table");
  table.className = "bench-table";
  table.innerHTML =
    "<thead><tr><th>op</th><th>n</th><th>p50</th><th>p95</th><th>p99</th></tr></thead>";
  const tbody = document.createElement("tbody");
  const cell = (v) => (v == null || Number.isNaN(v) ? "\u2014" : v.toLocaleString());
  for (const op of ops) {
    const s = srcByOp[op];
    const tr = document.createElement("tr");
    // op is untrusted (from the ?d= payload); set it via textContent, not
    // innerHTML, to avoid injection. Numeric cells are safe.
    const th = document.createElement("th");
    th.textContent = op;
    tr.appendChild(th);
    const numCells =
      `<td>${s ? cell(s.samples) : "\u2014"}</td>` +
      `<td>${s ? cell(s.p50) : "\u2014"}</td>` +
      `<td>${s ? cell(s.p95) : "\u2014"}</td>` +
      `<td>${s ? cell(s.p99) : "\u2014"}</td>`;
    th.insertAdjacentHTML("afterend", numCells);
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  el.appendChild(table);
}

/**
 * Render a standard benchmark (commit,p50,p95,p99).
 * Single stacked bar chart: history, with the PR commit highlighted as an
 * extra bar when one is given. Pass prRow=null to render pure history with
 * no highlighted bar.
 */
function renderStandard(baseline, prRow, prCommit) {
  destroyCharts();
  const { canvas, table } = createCanvas(null);

  const rows = baseline.rows.slice(-MAX_BASELINE_COMMITS);
  const commits = rows.map((r) => r[0].slice(0, SHORT_SHA));
  const labels = prRow ? [...commits, prCommit.slice(0, SHORT_SHA)] : commits;

  const p50Data = rows.map((r) => +r[1]);
  const p95Delta = rows.map((r) => +r[2] - +r[1]);
  const p99Delta = rows.map((r) => +r[3] - +r[2]);

  if (prRow) {
    p50Data.push(+prRow[1]);
    p95Delta.push(+prRow[2] - +prRow[1]);
    p99Delta.push(+prRow[3] - +prRow[2]);
  }

  const prIdx = prRow ? labels.length - 1 : -1;
  const abs = makeAbs(p50Data, p95Delta, p99Delta);
  // Dev tip = last baseline bar (before the PR bar, when present).
  const devIdx = prRow ? labels.length - 2 : labels.length - 1;
  // Default target: the PR bar, or the latest commit for history-only.
  const defaultSel = prIdx >= 0 ? prIdx : labels.length - 1;

  const chart = new Chart(canvas, {
    type: "bar",
    data: {
      labels,
      datasets: [
        { label: "p50", data: p50Data, borderWidth: 0 },
        { label: "p95 \u2212 p50", data: p95Delta, borderWidth: 0 },
        { label: "p99 \u2212 p95", data: p99Delta, borderWidth: 0 },
      ],
    },
    options: {
      responsive: true,
      onClick: (_evt, els) => {
        if (els.length) selectBar(chart, labels, table, abs, devIdx, els[0].index);
      },
      plugins: {
        legend: { labels: { color: "#e0e0e0", font: { size: 11 } } },
        tooltip: percentileTooltip(abs),
      },
      scales: {
        x: { stacked: true, ticks: { color: "#888", font: { size: 9 }, maxRotation: 60 }, grid: { color: "#0f3460" } },
        y: { stacked: true, ticks: { color: "#888" }, grid: { color: "#0f3460" }, title: { display: true, text: "Latency (\u03bcs)", color: "#888" } },
      },
    },
  });
  selectBar(chart, labels, table, abs, devIdx, defaultSel);
  chartInstances.push(chart);
}

/**
 * Render a sized benchmark (commit,size,p50,p95,p99).
 * One chart per size bucket. Each chart shows baseline history, with the PR
 * commit's stacked bar highlighted when prRows is non-empty. Pass an empty
 * prRows array to render pure history for every size found in the baseline.
 */
function renderSized(baseline, prRows, prCommit) {
  destroyCharts();

  const hasPr = prRows.length > 0;
  const sizes = hasPr
    ? [...new Set(prRows.map((r) => r[1]))]
    : [...new Set(baseline.rows.map((r) => r[1]))];

  // Group baseline rows by size
  const baseBySize = {};
  for (const row of baseline.rows) {
    const size = row[1];
    if (!baseBySize[size]) baseBySize[size] = [];
    baseBySize[size].push(row);
  }

  // PR values by size
  const prBySize = {};
  for (const row of prRows) {
    prBySize[row[1]] = { p50: +row[2], p95: +row[3], p99: +row[4] };
  }

  for (const size of sizes) {
    const { canvas, table } = createCanvas(size);

    // Baseline history for this size (last N commits)
    const sizeRows = (baseBySize[size] || []).slice(-MAX_BASELINE_COMMITS);
    const commits = sizeRows.map((r) => r[0].slice(0, SHORT_SHA));
    const labels = hasPr ? [...commits, prCommit.slice(0, SHORT_SHA)] : commits;

    const p50Data = sizeRows.map((r) => +r[2]);
    const p95Delta = sizeRows.map((r) => +r[3] - +r[2]);
    const p99Delta = sizeRows.map((r) => +r[4] - +r[3]);

    if (hasPr) {
      const pr = prBySize[size];
      if (pr) {
        p50Data.push(pr.p50);
        p95Delta.push(pr.p95 - pr.p50);
        p99Delta.push(pr.p99 - pr.p95);
      } else {
        p50Data.push(null);
        p95Delta.push(null);
        p99Delta.push(null);
      }
    }

    const prIdx = hasPr ? labels.length - 1 : -1;
    const abs = makeAbs(p50Data, p95Delta, p99Delta);
    const devIdx = hasPr ? labels.length - 2 : labels.length - 1;
    const defaultSel = prIdx >= 0 ? prIdx : labels.length - 1;

    const chart = new Chart(canvas, {
      type: "bar",
      data: {
        labels,
        datasets: [
          { label: "p50", data: p50Data, borderWidth: 0 },
          { label: "p95 \u2212 p50", data: p95Delta, borderWidth: 0 },
          { label: "p99 \u2212 p95", data: p99Delta, borderWidth: 0 },
        ],
      },
      options: {
        responsive: true,
        onClick: (_evt, els) => {
          if (els.length) selectBar(chart, labels, table, abs, devIdx, els[0].index);
        },
        plugins: {
          legend: { labels: { color: "#e0e0e0", font: { size: 11 } } },
          tooltip: percentileTooltip(abs),
        },
        scales: {
          x: { stacked: true, ticks: { color: "#888", font: { size: 9 }, maxRotation: 60 }, grid: { color: "#0f3460" } },
          y: { stacked: true, ticks: { color: "#888" }, grid: { color: "#0f3460" }, title: { display: true, text: "Latency (\u03bcs)", color: "#888" } },
        },
      },
    });
    selectBar(chart, labels, table, abs, devIdx, defaultSel);
    chartInstances.push(chart);
  }
}

// --- Hosted trends ---

/** Split a line of CSV into its fields, which may be quoted, as the tables of the
 * performance counters are (their names have commas). */
function splitCsvLine(line) {
  const fields = [""];
  let quoted = false;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (quoted && c === '"' && line[i + 1] === '"') {
      fields[fields.length - 1] += c;
      i++;
    } else if (c === '"') {
      quoted = !quoted;
    } else if (c === "," && !quoted) {
      fields.push("");
    } else {
      fields[fields.length - 1] += c;
    }
  }
  return fields;
}

/** Fetch a history of a hosted runner (`data/<runner>/<name>_<machine>_<arch>.csv`) as
 * objects keyed by its columns, or null if it has none: the trend, the ratios of the p50s
 * of the nightly comparisons with the anchor (date,commit,anchor,benchmark,anchor_median,
 * head_median,ratio,ci_low,ci_high), or the performance counters of the commits that they
 * compared (date,commit,benchmark,table,mode,counter,samples,p50,p95,p99). */
async function fetchHosted(runner, name, machine, arch) {
  try {
    const resp = await fetch(`data/${runner}/${name}_${machine}_${arch}.csv`);
    if (!resp.ok) return null;
    const lines = (await resp.text()).trim().split("\n");
    const header = splitCsvLine(lines[0]);
    const rows = lines.slice(1).map((l) => {
      const cells = splitCsvLine(l);
      return Object.fromEntries(header.map((h, i) => [h, cells[i]]));
    });
    return rows;
  } catch {
    return null;
  }
}

/** Render, below the history of a benchmark, its ratio to the anchor (head
 * over anchor) in each nightly comparison, with its 95% confidence interval. */
function renderTrend(trend, benchKey) {
  const rows = trend.filter((r) => r.benchmark === benchKey).slice(-MAX_BASELINE_COMMITS);
  if (rows.length === 0) return;
  const { canvas, table } = createCanvas("p50 ratio to the anchor (head over anchor)");
  const labels = rows.map((r) => `${r.date} ${r.commit.slice(0, SHORT_SHA)}`);
  const series = (key) => rows.map((r) => +r[key]);
  const chart = new Chart(canvas, {
    type: "line",
    data: {
      labels,
      datasets: [
        // The interval is the band between its two bounds.
        {
          label: "95% CI",
          data: series("ci_high"),
          borderWidth: 0,
          pointRadius: 0,
          fill: "+1",
          backgroundColor: "rgba(0, 173, 181, 0.25)",
        },
        { label: "", data: series("ci_low"), borderWidth: 0, pointRadius: 0, fill: false },
        {
          label: "ratio",
          data: series("ratio"),
          borderColor: "#00ffd5",
          backgroundColor: "#00ffd5",
        },
      ],
    },
    options: {
      responsive: true,
      plugins: {
        legend: {
          labels: { color: "#e0e0e0", font: { size: 11 }, filter: (item) => item.text !== "" },
        },
        tooltip: {
          // Only the ratio has a tooltip, which describes its band too.
          filter: (item) => item.datasetIndex === 2,
          callbacks: {
            label(ctx) {
              const r = rows[ctx.dataIndex];
              const anchor = r.anchor.slice(0, SHORT_SHA);
              return `ratio ${r.ratio} (95% CI ${r.ci_low}\u2013${r.ci_high}), ` +
                `anchor ${anchor}: ${r.anchor_median} \u03bcs, head: ${r.head_median} \u03bcs`;
            },
          },
        },
      },
      scales: {
        x: {
          ticks: { color: "#888", font: { size: 9 }, maxRotation: 60 },
          grid: { color: "#0f3460" },
        },
        y: {
          ticks: { color: "#888" },
          grid: { color: "#0f3460" },
          title: { display: true, text: "head / anchor", color: "#888" },
        },
      },
    },
  });
  chartInstances.push(chart);
  const last = rows[rows.length - 1];
  table.textContent =
    `Last: ${last.date}, ${last.commit.slice(0, SHORT_SHA)} vs anchor ` +
    `${last.anchor.slice(0, SHORT_SHA)}: ratio ${last.ratio} ` +
    `(95% CI ${last.ci_low}\u2013${last.ci_high}). Above 1, the head is slower than the anchor.`;
}

// Colors of the p50, p95, and p99 of the charts of the performance counters.
const PERCENTILE_COLORS = ["#00adb5", "#e2b93d", "#e94560"];

/** Render, below the trend of a benchmark, the p50, p95, and p99 per sample of each of its
 * performance counters, in each nightly comparison with the anchor: one chart per counter
 * and table of nanvix-bench (see the Performance Counters section of doc/benchmark.md). */
function renderCounters(counters, benchKey) {
  const series = new Map();
  for (const r of counters.filter((r) => r.benchmark === benchKey)) {
    const title = `${r.counter} of ${r.table} (${r.mode})`;
    if (!series.has(title)) series.set(title, []);
    series.get(title).push(r);
  }
  for (const [title, all] of series) {
    const rows = all.slice(-MAX_BASELINE_COMMITS);
    const { canvas, table } = createCanvas(title);
    // A counter without samples has no percentiles ("-").
    const value = (v) => (v === "-" ? null : +v);
    const chart = new Chart(canvas, {
      type: "line",
      data: {
        labels: rows.map((r) => `${r.date} ${r.commit.slice(0, SHORT_SHA)}`),
        datasets: ["p50", "p95", "p99"].map((p, i) => ({
          label: p,
          data: rows.map((r) => value(r[p])),
          borderColor: PERCENTILE_COLORS[i],
          backgroundColor: PERCENTILE_COLORS[i],
        })),
      },
      options: {
        responsive: true,
        plugins: { legend: { labels: { color: "#e0e0e0", font: { size: 11 } } } },
        scales: {
          x: {
            ticks: { color: "#888", font: { size: 9 }, maxRotation: 60 },
            grid: { color: "#0f3460" },
          },
          y: {
            ticks: { color: "#888" },
            grid: { color: "#0f3460" },
            title: { display: true, text: rows[0].counter, color: "#888" },
          },
        },
      },
    });
    chartInstances.push(chart);
    const last = rows[rows.length - 1];
    table.textContent =
      `Last: ${last.date}, ${last.commit.slice(0, SHORT_SHA)}: p50 ${last.p50}, ` +
      `p95 ${last.p95}, p99 ${last.p99}, over ${last.samples} samples. Like the absolute ` +
      `numbers, the counts vary with the hosts that GitHub assigns.`;
  }
}

// --- Main ---

const SIZED_BENCHMARKS = new Set([
  "warm-start-gateway",
  "warm-start-vmm",
  "warm-start-socket",
]);

// Benchmarks that report per-operation latency tables
// (commit,section,operation,samples,p50,p95,p99), mapped to the unit of their
// latencies.
const OPERATION_BENCHMARKS = new Map([
  ["syscall-bench", "ns"],
  ["vfs-bench", "\u03bcs"],
]);

// Standard benchmark suite, used to build a default history-only payload
// when the URL has no ?d= param (i.e. what the bare-metal runners ran, on
// microvm/X64).
const DEFAULT_BENCHMARKS = [
  "boot-time",
  "cold-start",
  "cold-start-uvm",
  "snapshot-restore",
  "syscall-bench",
  "vfs-bench",
  "warm-start-gateway",
  "warm-start-vmm",
  "warm-start-socket",
];

// Runners whose histories the site shows, with their descriptions. Each night, the hosted
// runners compare the tip of dev with an anchor in the same job: the ratio of their p50s is the
// trend, while their absolute numbers also vary with the hosts that GitHub assigns. The bare-metal
// histories ended when their runners were retired, on 2026-12-10.
const RUNNERS = new Map([
  ["linux-hosted", "Linux (KVM), GitHub-hosted"],
  ["windows-hosted", "Windows (WHP), GitHub-hosted"],
  ["linux-baremetal", "Linux, bare metal: archive (until 2026-12-10)"],
  ["windows-baremetal", "Windows, bare metal: archive (until 2026-12-10)"],
]);

// Benchmarks that the hosted runners compare (AB_BENCHMARKS of benchmark-hosted.yml).
const HOSTED_BENCHMARKS = ["boot-time", "cold-start", "cold-start-uvm"];

/** Whether the runner label names GitHub-hosted runners. */
function isHosted(runner) {
  return runner.endsWith("-hosted");
}

/** Detect the hosted runner-label matching the platform this browser is
 * running on. Used to pick a sensible default history dir when the URL has
 * no ?d= param. */
function detectPlatformRunnerLabel() {
  const platform =
    (navigator.userAgentData && navigator.userAgentData.platform) ||
    navigator.platform ||
    navigator.userAgent ||
    "";
  return /win/i.test(platform) ? "windows-hosted" : "linux-hosted";
}

/** Build a history-only payload (no PR/highlighted commit) for a runner, on
 * microvm/X64, listing every benchmark that the runner ran. Used as a
 * fallback when the URL has no ?d= param, and when another runner is
 * selected. */
function defaultHistoryPayload(runner) {
  const b = {};
  for (const bench of isHosted(runner) ? HOSTED_BENCHMARKS : DEFAULT_BENCHMARKS) b[bench] = true;
  return { r: runner, m: "microvm", a: "X64", h: true, b };
}

/**
 * Render an operation benchmark (commit,section,operation,samples,p50,p95,p99)
 * whose latencies are in `unit`.
 * One chart per section. X-axis = operations, grouped stacked bars: dev vs PR.
 * Pass an empty prRows array to render only the latest baseline commit, with
 * no separate PR series.
 */
function renderOperations(baseline, prRows, prCommit, unit) {
  destroyCharts();

  const hasPr = prRows.length > 0;

  // Group PR rows by section
  const prBySec = {};
  for (const row of prRows) {
    const sec = row[1];
    if (!prBySec[sec]) prBySec[sec] = [];
    prBySec[sec].push(row);
  }

  // Group baseline by section, take latest commit only
  const baseBySec = {};
  if (baseline.rows.length > 0) {
    const latestCommit = baseline.rows[baseline.rows.length - 1][0];
    for (const row of baseline.rows) {
      if (row[0] !== latestCommit) continue;
      const sec = row[1];
      if (!baseBySec[sec]) baseBySec[sec] = [];
      baseBySec[sec].push(row);
    }
  }

  const sections = hasPr
    ? [...new Set(prRows.map((r) => r[1]))]
    : Object.keys(baseBySec);

  for (const sec of sections) {
    const { canvas, table } = createCanvas(sec);
    const prOps = prBySec[sec] || [];
    const baseOps = baseBySec[sec] || [];

    // Operations as x-axis labels (from PR data, or baseline when there's no PR).
    const ops = (hasPr ? prOps : baseOps).map((r) => r[2]);

    // Index baseline by operation
    const baseByOp = {};
    for (const row of baseOps) {
      baseByOp[row[2]] = { p50: +row[4], p95: +row[5], p99: +row[6], samples: +row[3] };
    }

    const prByOp = {};
    for (const row of prOps) {
      prByOp[row[2]] = { p50: +row[4], p95: +row[5], p99: +row[6], samples: +row[3] };
    }

    // Side table: target values (PR when present, else latest baseline).
    renderOperationTable(table, ops, hasPr ? prByOp : baseByOp);

    // Stacked deltas
    const devP50 = ops.map((o) => baseByOp[o]?.p50 ?? null);
    const devP95d = ops.map((o) => baseByOp[o] ? baseByOp[o].p95 - baseByOp[o].p50 : null);
    const devP99d = ops.map((o) => baseByOp[o] ? baseByOp[o].p99 - baseByOp[o].p95 : null);

    let devLabels;
    let devColors;
    if (hasPr) {
      devLabels = ["dev p50", "dev p95\u2212p50", "dev p99\u2212p95"];
      devColors = ["#00adb580", "#e2b93d80", "#e9456080"];
    } else {
      devLabels = ["p50", "p95 \u2212 p50", "p99 \u2212 p95"];
      devColors = ["#00adb5", "#e2b93d", "#e94560"];
    }

    const datasets = [
      { label: devLabels[0], data: devP50, backgroundColor: devColors[0], stack: "dev", borderWidth: 0 },
      { label: devLabels[1], data: devP95d, backgroundColor: devColors[1], stack: "dev", borderWidth: 0 },
      { label: devLabels[2], data: devP99d, backgroundColor: devColors[2], stack: "dev", borderWidth: 0 },
    ];

    if (hasPr) {
      const prP50 = ops.map((o) => prByOp[o]?.p50 ?? null);
      const prP95d = ops.map((o) => prByOp[o] ? prByOp[o].p95 - prByOp[o].p50 : null);
      const prP99d = ops.map((o) => prByOp[o] ? prByOp[o].p99 - prByOp[o].p95 : null);
      datasets.push(
        { label: "PR p50", data: prP50, backgroundColor: "#00ffd5", stack: "pr", borderWidth: 0 },
        { label: "PR p95\u2212p50", data: prP95d, backgroundColor: "#ffe066", stack: "pr", borderWidth: 0 },
        { label: "PR p99\u2212p95", data: prP99d, backgroundColor: "#ff6b81", stack: "pr", borderWidth: 0 }
      );
    }

    const chart = new Chart(canvas, {
      type: "bar",
      data: {
        labels: ops,
        datasets,
      },
      options: {
        responsive: true,
        plugins: {
          legend: { labels: { color: "#e0e0e0", font: { size: 11 } } },
          tooltip: {
            callbacks: {
              label(ctx) {
                const op = ops[ctx.dataIndex];
                const isPr = ctx.dataset.stack === "pr";
                const src = isPr ? prByOp[op] : baseByOp[op];
                if (!src) return "";
                const di = ctx.datasetIndex % 3;
                const name = ["p50", "p95", "p99"][di];
                const a = [src.p50, src.p95, src.p99][di];
                const who = hasPr ? (isPr ? "PR " : "dev ") : "";
                let d = "";
                if (isPr && baseByOp[op]) {
                  const b = [baseByOp[op].p50, baseByOp[op].p95, baseByOp[op].p99][di];
                  d = ` (${formatDelta(a, b)} vs dev)`;
                }
                return `${who}${name}: ${a.toLocaleString()} ${unit}${d}`;
              },
              afterBody(items) {
                const op = ops[items[0].dataIndex];
                const src = prByOp[op] || baseByOp[op];
                return src ? `samples: ${src.samples}` : "";
              },
            },
          },
        },
        scales: {
          x: { stacked: true, ticks: { color: "#888" }, grid: { color: "#0f3460" } },
          y: { stacked: true, ticks: { color: "#888" }, grid: { color: "#0f3460" }, title: { display: true, text: `Latency (${unit})`, color: "#888" } },
        },
      },
    });
    chartInstances.push(chart);
  }
}

// Number of the latest call of renderBench(). A call that finds a later one
// started while it waited for its data renders nothing, so that the charts of
// an earlier selection cannot replace those of the current one.
let renderGeneration = 0;

async function renderBench(benchKey, payload) {
  const generation = ++renderGeneration;
  const status = document.getElementById("status");
  const historyOnly = !!payload.h;

  const baseline = await fetchBaseline(
    benchKey,
    payload.r || "linux-baremetal",
    payload.m || "microvm",
    payload.a || "X64"
  );
  if (generation !== renderGeneration) return;

  if (historyOnly) {
    const runner = payload.r || "linux-baremetal";
    const [machine, arch] = [payload.m || "microvm", payload.a || "X64"];
    const [trend, counters] = isHosted(runner)
      ? await Promise.all([
          fetchHosted(runner, "nanvix_bench_ab_trend", machine, arch),
          fetchHosted(runner, "nanvix_bench_ab_counters", machine, arch),
        ])
      : [null, null];
    if (generation !== renderGeneration) return;
    if (!baseline) {
      status.textContent = `No history data for ${benchKey}`;
      destroyCharts();
      return;
    }
    if (OPERATION_BENCHMARKS.has(benchKey)) {
      renderOperations(baseline, [], payload.c, OPERATION_BENCHMARKS.get(benchKey));
    } else if (SIZED_BENCHMARKS.has(benchKey)) {
      renderSized(baseline, [], payload.c);
    } else {
      renderStandard(baseline, null, payload.c);
    }
    if (trend) renderTrend(trend, benchKey);
    if (counters) renderCounters(counters, benchKey);
    status.textContent = "";
    return;
  }

  const csvBlob = payload.b[benchKey];
  if (!csvBlob) {
    status.textContent = `No data for ${benchKey}`;
    destroyCharts();
    return;
  }

  const prData = decodeCsv(csvBlob);

  if (OPERATION_BENCHMARKS.has(benchKey)) {
    const prRows = prData.rows.filter((r) => r[0] === payload.c);
    renderOperations(
      baseline || { header: prData.header, rows: [] },
      prRows,
      payload.c,
      OPERATION_BENCHMARKS.get(benchKey)
    );
  } else if (SIZED_BENCHMARKS.has(benchKey)) {
    const prRows = prData.rows.filter((r) => r[0] === payload.c);
    renderSized(
      baseline || { header: prData.header, rows: [] },
      prRows,
      payload.c
    );
  } else {
    const prRow = prData.rows.find((r) => r[0] === payload.c) || prData.rows[0];
    renderStandard(
      baseline || { header: prData.header, rows: [] },
      prRow,
      payload.c
    );
  }

  status.textContent = "";
}

/** Show a payload: its runner, its commit, and its benchmarks, rendering the
 * first one. */
function showPayload(payload) {
  const status = document.getElementById("status");
  const select = document.getElementById("bench-select");
  const commitLabel = document.getElementById("commit-label");
  const runnerLabel = document.getElementById("runner-label");

  commitLabel.textContent = payload.h
    ? "history only"
    : `commit ${payload.c.slice(0, SHORT_SHA)}`;
  runnerLabel.textContent = payload.r ? RUNNERS.get(payload.r) || payload.r : "";

  const benchKeys = Object.keys(payload.b);
  if (benchKeys.length === 0) {
    status.textContent = "Payload contains no benchmark data.";
    return;
  }

  select.disabled = false;
  select.innerHTML = "";
  for (const key of benchKeys) {
    const opt = document.createElement("option");
    opt.value = key;
    opt.textContent = key;
    select.appendChild(opt);
  }

  select.onchange = () => renderBench(select.value, payload);
  renderBench(benchKeys[0], payload);
}

function init() {
  const runnerSelect = document.getElementById("runner-select");
  const payload = decodePayload() || defaultHistoryPayload(detectPlatformRunnerLabel());

  // The history of another runner can replace a history-only payload, but
  // not the results of a commit.
  const runners = new Map(RUNNERS);
  if (payload.r && !runners.has(payload.r)) runners.set(payload.r, payload.r);
  for (const [id, name] of runners) {
    const opt = document.createElement("option");
    opt.value = id;
    opt.textContent = name;
    runnerSelect.appendChild(opt);
  }
  runnerSelect.value = payload.r || "";
  runnerSelect.disabled = !payload.h;
  runnerSelect.onchange = () => showPayload(defaultHistoryPayload(runnerSelect.value));

  showPayload(payload);
}

document.addEventListener("DOMContentLoaded", init);
