const cores = [18, 41, 28, 53, 32, 25, 76, 22, 38, 20, 64, 36, 29, 31, 25, 35];
const cpu = Math.round(cores.reduce((a, b) => a + b) / cores.length);
const processes = [
  [4182, "rustc", "86.4", 418], [2804, "clangd", "37.1", 296],
  [1923, "nextty", "8.3", 84], [4190, "cargo", "3.2", 52],
  [1240, "gnome-shell", "1.7", 183], [2131, "zsh", "0.4", 9],
  [1926, "dbus-broker", "0.2", 6], [981, "pipewire", "0.1", 12],
];
const paging = {
  title: "Paging traffic", unit: "MiB/s", max: 0.5,
  series: [["Page in", [0, 0, 0.06, 0.06, 0, 0, 0.13, 0.31, 0, 0, 0.06, 0.08]],
           ["Page out", [0.08, 0.12, 0.25, 0.21, 0.16, 0.14, 0.36, 0.48, 0.18, 0.12, 0.14, 0.22]]],
};
const pages = {
  CPU: {
    title: "CPU utilization", value: cpu, unit: "%",
    facts: [["Load · 1 / 5 / 15 min", "2.41 / 2.13 / 1.88"], ["I/O wait", "0.8%"], ["Running threads", "4 / 624"]],
    history: {title: "Total utilization", unit: "%", max: 100,
      series: [["CPU", [16, 19, 18, 22, 17, 18, 33, 41, 37, 44, 32, 28, 29, 47, 61, 79, 77, 57, 64, 44, 46, 40, 34, 38, 38, cpu]]]},
    detail: "Logical cores", note: cores.length + " online",
  },
  MEM: {
    title: "Physical memory", value: "12.6", unit: "GiB",
    facts: [["Total", "32.0 GiB"], ["Available", "19.4 GiB"], ["Pressure · 10s", "0.0%"]],
    history: {title: "Memory in use", unit: "GiB", max: 32,
      series: [["Used", [9.2, 9.3, 10.5, 11.8, 11.8, 11.3, 11.5, 13.8, 14, 12.9, 12.6, 12.6]]]},
    detail: "Memory counters", columns: ["Counter", "GiB"],
    rows: [["Available", "19.4"], ["Free", "11.3"], ["Cached", "8.4"], ["Buffers", "0.3"]],
  },
  SWAP: {
    title: "Swap in use", value: "0.8", unit: "GiB",
    facts: [["Total", "8.0 GiB"], ["Free", "7.2 GiB"], ["Utilization", "10.0%"]],
    history: {title: "Swap occupancy", unit: "GiB", max: 8,
      series: [["Used", [0.51, 0.51, 0.52, 0.55, 0.55, 0.55, 0.62, 0.68, 0.73, 0.73, 0.80, 0.80]]]},
    detail: paging.title,
  },
  DISK: {
    title: "Disk read", value: "24.0", unit: "MiB/s",
    facts: [["Write", "12.0 MiB/s"], ["Used / total", "184 / 512 GiB"], ["I/O pressure · 10s", "0.4%"]],
    history: {title: "Disk throughput", unit: "MiB/s", max: 64,
      series: [["Read", [4, 7, 4, 20, 27, 18, 9, 42, 59, 21, 18, 24]],
               ["Write", [3, 3, 5, 9, 12, 6, 6, 21, 19, 13, 18, 12]]]},
    detail: "Block devices", columns: ["Device", "Read · MiB/s", "Write · MiB/s", "Busy"],
    rows: [["nvme0n1", "18.4", "9.6", "22%"], ["sda", "5.6", "2.4", "8%"]],
  },
  NETWORK: {
    title: "Network receive", value: "2.4", unit: "MiB/s",
    facts: [["Transmit", "0.6 MiB/s"], ["Interface", "enp3s0"], ["Dropped · RX / TX", "0 / 0"]],
    history: {title: "Interface throughput", unit: "MiB/s", max: 8,
      series: [["RX", [0.8, 0.9, 0.8, 3.4, 4.2, 2.8, 1.1, 6.4, 5.6, 2.1, 1.9, 2.4]],
               ["TX", [0.2, 0.2, 0.4, 0.7, 0.8, 0.4, 0.3, 1.6, 1.4, 0.9, 0.5, 0.6]]]},
    detail: "Interface counters", note: "enp3s0", columns: ["Counter", "RX", "TX"],
    rows: [["Total · GiB", "18.2", "4.7"], ["Errors", 0, 0], ["Dropped", 0, 0]],
  },
  PROCESS: {
    title: "Processes", value: 148, unit: "",
    facts: [["Running", "4"], ["Sleeping", "144"], ["Threads", "624"]],
    detail: "Top processes", note: "8 of 148 · CPU descending",
    columns: ["PID", "Command", "CPU %", "RSS MiB"], rows: processes,
  },
};

const layouts = [
  ["A", "Stack", "M4 3H119V22H4Z M4 29H56 M67 29H119 M4 36H56 M67 36H119"],
  ["B", "Split", "M4 3H32V24H4Z M39 3H119V24H39Z M4 36V31 M14 36V29 M24 36V33 M34 36V26 M44 36V30 M54 36V28 M64 36V32 M74 36V26 M84 36V30 M94 36V28 M104 36V32 M114 36V29"],
  ["C", "Ledger", "M4 3H32V12H4Z M39 3H119V12H39Z M4 19H119 M4 25H119 M4 31H119 M4 37H119"],
];

const select = (id) => document.getElementById(id);
const layoutsBar = select("layouts"), tabs = select("resources"), panel = select("panel");
const tabNames = Object.keys(pages);
let layout = "C", resource = "CPU";
layoutsBar.innerHTML = layouts.map(([id, name, path]) => `
  <button class="choice" data-id="${id}">
    <svg class="thumb" viewBox="0 0 125 42" aria-hidden="true"><path d="${path}" fill="none" stroke="currentColor" stroke-width="1.4"/></svg>
    <span class="choice-name"><span class="letter">${id}</span>${name}</span>
  </button>`).join("");
tabs.innerHTML = tabNames.map((id) =>
  `<button role="tab" id="tab-${id}" data-id="${id}" aria-controls="panel">${id}</button>`).join("");

function chart({title, unit, max, series}, secondary = false) {
  const point = (value, i, n) => [i / (n - 1) * 600, 100 - value / max * 100];
  const traces = series.map(([, values], s) => {
    const xy = values.map((v, i) => point(v, i, values.length));
    const path = xy.map(([x, y], i) => `L${x.toFixed(2)},${y.toFixed(2)}${i < xy.length-1 ? "H" + xy[i+1][0].toFixed(2) : ""}`).join(" ").replace("L", "M");
    const shade = series.length === 1 ? `<path class="area" d="${path} V100 H0 Z"/>` : "";
    return `${shade}<path class="trace ${s ? "other" : ""}" d="${path}"/>`;
  }).join("");
  const legend = series.length > 1 ? series.map(([name, v]) =>
    `<span class="key"><i></i>${name} ${v.at(-1)}</span>`).join("") : "";
  return `<figure class="${secondary ? "secondary" : "history"}" aria-label="${title}, ${unit}, last 60 seconds">
    <figcaption><span>${secondary ? unit : title + " · " + unit}</span><span class="keys">${legend}</span></figcaption>
    <div class="chart"><div class="axis-y"><span>${max}</span><span>${max/2}</span><span>0</span></div>
      <svg class="plot" viewBox="0 0 600 100" preserveAspectRatio="none" aria-hidden="true">
        <path class="grid" fill="none" d="M0 0H600 M0 50H600 M0 100H600"/>${traces}
      </svg>
      <div class="axis-x"><span>−60s</span><span>−30s</span><span>now</span></div>
    </div></figure>`;
}

function detail(page) {
  if (resource === "SWAP") return chart(paging, true);
  if (resource === "CPU") return `<ul class="cores">${cores.map((v, i) =>
    `<li class="core" style="--value:${v}%"><span>cpu${i}</span><span class="meter" aria-hidden="true"><i></i></span><b>${v}%</b></li>`).join("")}</ul>`;
  return `<table aria-label="${page.detail}" class="${resource === "PROCESS" ? "process-table" : ""}"><thead><tr>
    ${page.columns.map((c) => `<th scope="col">${c}</th>`).join("")}</tr></thead><tbody>
    ${page.rows.map((row) => `<tr>${row.map((v) => `<td>${v}</td>`).join("")}</tr>`).join("")}</tbody></table>`;
}

function render() {
  const page = pages[resource];
  select("instrument").dataset.layout = layout;
  for (const button of layoutsBar.children) button.setAttribute("aria-pressed", button.dataset.id === layout);
  for (const button of tabs.children) {
    const selected = button.dataset.id === resource;
    button.setAttribute("aria-selected", selected);
    button.tabIndex = selected ? 0 : -1;
  }
  panel.classList.toggle("no-history", !page.history);
  panel.setAttribute("aria-labelledby", "tab-" + resource);
  panel.innerHTML = `
    <header class="reading"><h2>${page.title}</h2><div class="number">${page.value}<small>${page.unit}</small></div></header>
    <dl class="facts">${page.facts.map(([key, val]) => `<div><dt>${key}</dt><dd>${val}</dd></div>`).join("")}</dl>
    ${page.history ? chart(page.history) : ""}
    <section class="detail"><div class="detail-head"><h3>${page.detail}</h3><span>${page.note || ""}</span></div>${detail(page)}</section>`;
}

layoutsBar.addEventListener("click", (e) => {
  const button = e.target.closest("button");
  if (button) { layout = button.dataset.id; render(); }
});
tabs.addEventListener("click", (e) => {
  const button = e.target.closest("button");
  if (button) { resource = button.dataset.id; render(); }
});
tabs.addEventListener("keydown", (e) => {
  const i = tabNames.indexOf(resource), n = tabNames.length;
  const next = {ArrowLeft: (i+n-1)%n, ArrowRight: (i+1)%n, Home: 0, End: n-1}[e.key];
  if (next === undefined) return;
  e.preventDefault();
  resource = tabNames[next];
  render();
  tabs.children[next].focus();
});
render();
