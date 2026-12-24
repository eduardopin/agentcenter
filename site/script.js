(() => {
  "use strict";

  const copyText = async (text) => {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return;
    }

    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    document.body.append(textarea);
    textarea.select();
    const copied = document.execCommand("copy");
    textarea.remove();
    if (!copied) throw new Error("Copy command was not available");
  };

  document.querySelectorAll("[data-copy-target]").forEach((button) => {
    const label = button.querySelector(".copy-label");
    if (!label) return;

    const originalLabel = label.textContent;
    const liveRegion = document.getElementById("copy-status");
    const description = button.getAttribute("aria-label")?.replace(/^Copy /, "") || "text";
    let copying = false;
    let resetTimer;

    button.addEventListener("click", async () => {
      if (copying) return;

      const target = document.getElementById(button.dataset.copyTarget);
      if (!target) return;

      copying = true;
      if (resetTimer) window.clearTimeout(resetTimer);
      if (liveRegion) liveRegion.textContent = "";

      try {
        await copyText(target.innerText);
        label.textContent = "Copied";
        if (liveRegion) liveRegion.textContent = `Copied ${description}.`;
      } catch {
        label.textContent = "Select text";
        if (liveRegion) liveRegion.textContent = `Copy unavailable. Select ${description} manually.`;
      } finally {
        copying = false;
      }

      resetTimer = window.setTimeout(() => {
        label.textContent = originalLabel;
        resetTimer = undefined;
      }, 1800);
    });
  });
})();

/* The field: 680 cells, one per process of the recorded snapshot. The table in
   the page holds the data; this only moves cells between two arrangements of it. */
(() => {
  "use strict";

  const field = document.getElementById("field");
  const canvas = field?.querySelector("canvas");
  const ctx = canvas?.getContext("2d");
  if (!ctx) return;

  const TOTAL = 680;
  const WIDEST = 38;
  const MOVE_MS = 760;
  const ROW_DELAY_MS = 22;

  const stage = field.querySelector(".stage");
  const runs = [...field.querySelectorAll(".run")];
  const rest = field.querySelector(".rest");
  const radios = [...field.querySelectorAll('input[name="view"]')];
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
  const dark = window.matchMedia("(prefers-color-scheme: dark)");

  // Seeded shuffle: which cell belongs to which session is arbitrary, but stable.
  const slots = Array.from({ length: TOTAL }, (_, i) => i);
  let seed = 680162;
  for (let i = TOTAL - 1; i > 0; i--) {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    const j = seed % (i + 1);
    [slots[i], slots[j]] = [slots[j], slots[i]];
  }

  const cells = [];
  runs.forEach((run, row) => {
    const n = Number(run.style.getPropertyValue("--n"));
    const kind = run.closest("tr").classList.contains("mux") ? "mux" : "agent";
    for (let i = 0; i < n; i++) cells.push({ kind, row, i });
  });
  for (let i = 0; cells.length < TOTAL; i++) cells.push({ kind: "rest", row: 0, i });
  cells.forEach((cell, i) => { cell.slot = slots[i]; });

  let view = "processes";
  let progress = 0; // 0 = processes, 1 = sessions
  let frame = 0;
  let colors = {};

  const readColors = () => {
    const css = getComputedStyle(field);
    for (const name of ["process", "agent", "mux", "rest"]) {
      colors[name] = css.getPropertyValue(`--cell-${name}`).trim();
    }
  };

  const measure = () => {
    const box = stage.getBoundingClientRect();
    const ratio = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = Math.round(box.width * ratio);
    canvas.height = Math.round(box.height * ratio);
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);

    // Processes: the largest square grid that fits all 680 in the stage.
    let cols = 1;
    while (Math.floor(box.height / (box.width / cols)) * cols < TOTAL) cols++;
    const big = box.width / cols;

    const at = (element) => {
      const r = element.getBoundingClientRect();
      return { x: r.left - box.left, y: r.top - box.top, w: r.width, h: r.height };
    };
    const targets = runs.map(at);
    const band = at(rest);
    let restCols = 1;
    const restCount = TOTAL - runs.reduce((sum, run) => sum + Number(run.style.getPropertyValue("--n")), 0);
    while (Math.floor(band.h / (band.w / restCols)) * restCols < restCount) restCols++;
    const tiny = band.w / restCols;

    for (const cell of cells) {
      cell.a = [(cell.slot % cols) * big, Math.floor(cell.slot / cols) * big, big * 0.76];
      if (cell.kind === "rest") {
        cell.b = [band.x + (cell.i % restCols) * tiny, band.y + Math.floor(cell.i / restCols) * tiny, tiny * 0.7];
      } else {
        const t = targets[cell.row];
        const pitch = t.w / WIDEST;
        const size = Math.min(pitch * 0.8, t.h);
        cell.b = [t.x + cell.i * pitch, t.y + (t.h - size) / 2, size];
      }
    }
  };

  const ease = (t) => (t < 0.5 ? 8 * t ** 4 : 1 - (-2 * t + 2) ** 4 / 2);
  const span = MOVE_MS + ROW_DELAY_MS * runs.length;

  const draw = () => {
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    for (const cell of cells) {
      const delay = cell.kind === "rest" ? 0 : cell.row * ROW_DELAY_MS;
      const t = ease(Math.min(1, Math.max(0, (progress * span - delay) / MOVE_MS)));
      const x = cell.a[0] + (cell.b[0] - cell.a[0]) * t;
      const y = cell.a[1] + (cell.b[1] - cell.a[1]) * t;
      const size = cell.a[2] + (cell.b[2] - cell.a[2]) * t;
      ctx.beginPath();
      ctx.roundRect(x, y, size, size, size * 0.22);
      ctx.globalAlpha = 1 - t;
      ctx.fillStyle = colors.process;
      if (t < 1) ctx.fill();
      ctx.globalAlpha = t;
      ctx.fillStyle = colors[cell.kind];
      if (t > 0) ctx.fill();
    }
    ctx.globalAlpha = 1;
  };

  const show = (next, animate) => {
    view = next;
    field.dataset.view = view;
    for (const radio of radios) radio.checked = radio.value === view;
    cancelAnimationFrame(frame);
    const goal = view === "sessions" ? 1 : 0;
    field.dataset.settled = "false";
    if (!animate || reduced.matches) progress = goal;
    let last = performance.now();
    const step = (now) => {
      const delta = Math.max(0, now - last) / span;
      last = now;
      progress = goal ? Math.min(1, progress + delta) : Math.max(0, progress - delta);
      draw();
      if (progress === goal) field.dataset.settled = "true";
      else frame = requestAnimationFrame(step);
    };
    step(last);
  };

  const redraw = () => { readColors(); measure(); draw(); };

  field.classList.add("is-live");
  field.querySelector(".switch").hidden = false;
  readColors();
  measure();

  // Reduced motion: start on the answer and let the switch change it at once.
  // Otherwise the cells sort themselves once, the first time the field is seen.
  let introduced = reduced.matches;
  show(introduced ? "sessions" : "processes", false);

  for (const radio of radios) {
    radio.addEventListener("change", () => {
      introduced = true;
      show(radio.value, true);
    });
  }

  if (!introduced) {
    const observer = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      observer.disconnect();
      window.setTimeout(() => {
        if (introduced) return;
        introduced = true;
        show("sessions", true);
      }, 1400);
    }, { threshold: 0.45 });
    observer.observe(stage);
  }

  new ResizeObserver(redraw).observe(stage);
  dark.addEventListener("change", redraw);
})();

/* The cockpit: the desktop app's window, redrawn from one snapshot. SNAPSHOT is a
   field-for-field copy of crates/agentcenter/tests/fixtures/snapshots/cockpit.json,
   the app's test fixture (gen.py makes up its names and numbers). Every figure on
   screen is one of these values or arithmetic on them. A process is
   [pid, command, state, CPU %, PSS bytes, swap PSS bytes]. */
(() => {
  "use strict";

  const root = document.getElementById("ckp");
  if (!root) return;

  const SNAPSHOT = {
    machine: { cores: 16, cpu: 41.8, processes: 861, sessionProcesses: 62, memTotal: 40802189312, memAvailable: 18253611008, swapTotal: 28991029248, swapFree: 20401094656, load1: 13.4, stallFull: 1.0666666666666667, stallSome: 3.2, stallIo: 1.1, stallCpu: 1.1 },
    sessions: [
      {
        pid: 50200, agent: "pi", role: "agent", name: "relay-i18n", status: "idle", model: "pi-local-32b", provider: null,
        cwd: "/home/dev/src/relay", pane: "w5:p24",
        cpu: 21.4, pss: 809500672, swap: 472969134, stall: 1.0, ioBound: false,
        pending: true, ctx: null, tokensIn: null, tokensOut: null, spend30: null,
        burn: null, ctxTokens: null, window: null, windowInferred: false, cacheHit: null, reread: null, rec: null,
        reasons: [],
        procs: [
          [50200, "pi", "S", 0.79, 485490688, 388392550],
          [50201, "rustc", "S", 0.02, 37748736, 9871880],
          [50202, "rustc", "S", 0.67, 18874368, 1740140],
          [50203, "rg", "S", 0.0, 55574528, 8389341],
          [50204, "rg", "R", 10.09, 14680064, 3567317],
          [50205, "npm", "S", 8.98, 27262976, 7669220],
          [50206, "bash", "S", 0.71, 61865984, 6149160],
          [50207, "python3", "S", 0.13, 8388608, 2861989],
          [50208, "node", "S", 0.01, 47185920, 21244247],
          [50209, "bash", "S", 0.0, 52428800, 23083290]
        ]
      },
      {
        pid: 50000, agent: "claude", role: "agent", name: "atlas-api-auth-refactor", status: "busy", model: "claude-opus-5-5", provider: "anthropic",
        cwd: "/home/dev/src/atlas", pane: "w2:p14",
        cpu: 8.69, pss: 415236096, swap: 441302895, stall: 4.0, ioBound: false,
        pending: false, ctx: 18.0, tokensIn: 4340000, tokensOut: 60000, spend30: 55750,
        burn: 1115000, ctxTokens: 180000, window: 1000000, windowInferred: false, cacheHit: 0.922, reread: 0.359, rec: "CONTINUAR",
        reasons: [],
        procs: [
          [50000, "claude", "S", 7.03, 350224384, 420269260],
          [50001, "node", "S", 0.21, 2097152, 389070],
          [50002, "node", "S", 0.0, 24117248, 6513458],
          [50003, "cargo", "S", 1.45, 38797312, 14131107]
        ]
      },
      {
        pid: 50040, agent: "claude", role: "agent", name: "ledger-migration-v4", status: "idle", model: "claude-sonnet-5", provider: "anthropic",
        cwd: "/home/dev/src/ledger", pane: "w4:p32",
        cpu: 10.38, pss: 783286272, swap: 60962622, stall: 18.0, ioBound: false,
        pending: false, ctx: 62.0, tokensIn: 9980000, tokensOut: 120000, spend30: 135250,
        burn: 2705000, ctxTokens: 620000, window: 1000000, windowInferred: false, cacheHit: 0.902, reread: 0.333, rec: "COMPACTAR",
        reasons: [{ kind: "contexto_alto", ctx_pct: 62.0, limite_pct: 50 }, { kind: "handoff_velho", age_min: 300.0 }],
        procs: [
          [50040, "claude", "S", 0.28, 516947968, 0],
          [50041, "git", "S", 7.52, 20971520, 3829614],
          [50042, "rg", "S", 0.0, 2097152, 515416],
          [50043, "npm", "S", 0.61, 57671680, 26732946],
          [50044, "npm", "S", 0.0, 12582912, 4299277],
          [50045, "git", "S", 0.0, 46137344, 5702755],
          [50046, "python3", "S", 0.75, 46137344, 6687023],
          [50047, "python3", "S", 0.42, 10485760, 5027279],
          [50048, "rg", "S", 0.03, 22020096, 1528140],
          [50049, "npm", "S", 0.77, 45088768, 5630807],
          [50050, "cargo", "S", 0.0, 3145728, 1009365]
        ]
      },
      {
        pid: 50280, agent: "herdr", role: "multiplexer", name: "herdr", status: null, model: null, provider: null,
        cwd: "/home/dev", pane: null,
        cpu: 5.76, pss: 566231040, swap: 54256047, stall: 18.0, ioBound: false,
        pending: false, ctx: null, tokensIn: null, tokensOut: null, spend30: null,
        burn: null, ctxTokens: null, window: null, windowInferred: false, cacheHit: null, reread: null, rec: null,
        reasons: [],
        procs: [
          [50280, "herdr", "S", 1.32, 334495744, 0],
          [50281, "bash", "S", 0.0, 44040192, 21408611],
          [50282, "npm", "S", 0.0, 30408704, 2836284],
          [50283, "node", "S", 3.73, 46137344, 17843836],
          [50284, "npm", "S", 0.71, 33554432, 2404498],
          [50285, "python3", "S", 0.0, 23068672, 6457763],
          [50286, "rustc", "S", 0.0, 54525952, 3305055]
        ]
      },
      {
        pid: 50240, agent: "gemini", role: "agent", name: "tundra-onboarding", status: "idle", model: null, provider: "google",
        cwd: "/home/dev/src/tundra", pane: "w3:p9",
        cpu: 5.07, pss: 415236096, swap: 201421375, stall: 1.0, ioBound: false,
        pending: false, ctx: null, tokensIn: null, tokensOut: null, spend30: null,
        burn: null, ctxTokens: null, window: null, windowInferred: false, cacheHit: null, reread: null, rec: null,
        reasons: [],
        procs: [
          [50240, "gemini", "S", 2.26, 202375168, 161900134],
          [50241, "rg", "S", 0.0, 57671680, 6383794],
          [50242, "rustc", "R", 0.0, 5242880, 1197417],
          [50243, "bash", "S", 0.0, 44040192, 8923262],
          [50244, "bash", "S", 0.0, 17825792, 1815320],
          [50245, "node", "S", 2.73, 61865984, 12498912],
          [50246, "npm", "S", 0.08, 26214400, 8702536]
        ]
      },
      {
        pid: 50080, agent: "codex", role: "agent", name: "orbit-web-perf-pass", status: "blocked", model: "gpt-6-codex", provider: "openai",
        cwd: "/home/dev/src/orbit", pane: "w1:p5",
        cpu: 0.87, pss: 332398592, swap: 278647557, stall: 1.0, ioBound: false,
        pending: false, ctx: 77.4, tokensIn: 80300000, tokensOut: 60000, spend30: 430000,
        burn: 8600000, ctxTokens: 200000, window: 258400, windowInferred: false, cacheHit: 0.996, reread: 0.93, rec: "HANDOFF",
        reasons: [{ kind: "contexto_alto", ctx_pct: 77.39938080495357, limite_pct: 50 }, { kind: "releitura", share: 0.93, limite: 0.6, piso: 188115, turno: 20000, payback: 3.8 }],
        procs: [
          [50080, "codex", "S", 0.71, 224395264, 269274316],
          [50081, "rg", "S", 0.0, 59768832, 1897404],
          [50082, "git", "S", 0.16, 11534336, 1784428],
          [50083, "npm", "S", 0.0, 36700160, 5691409]
        ]
      },
      {
        pid: 50120, agent: "pi", role: "agent", name: "harbor-docs", status: "idle", model: "deepseek-ai/DeepSeek-V4.1-Flash", provider: "deepinfra",
        cwd: "/home/dev/src/harbor", pane: "w6:p29",
        cpu: 28.31, pss: 531628032, swap: 36148690, stall: 18.0, ioBound: false,
        pending: false, ctx: 23.4, tokensIn: 425000, tokensOut: 9000, spend30: 5500,
        burn: 110000, ctxTokens: 30000, window: 128000, windowInferred: true, cacheHit: 0.941, reread: 0.364, rec: "OCIOSA",
        reasons: [{ kind: "ociosa", idle_min: 132.5 }],
        procs: [
          [50120, "pi", "R", 16.12, 396361728, 0],
          [50121, "rustc", "S", 0.13, 3145728, 76787],
          [50122, "rustc", "S", 3.42, 28311552, 5455735],
          [50123, "rg", "S", 0.05, 44040192, 13929861],
          [50124, "cargo", "S", 2.15, 23068672, 2330353],
          [50125, "rg", "S", 0.0, 8388608, 4155876],
          [50126, "python3", "S", 0.41, 7340032, 3491060],
          [50127, "git", "S", 6.03, 12582912, 5918574],
          [50128, "python3", "S", 0.0, 8388608, 790444]
        ]
      },
      {
        pid: 50160, agent: "claude", role: "agent", name: "quill-flaky-tests", status: "busy", model: "claude-haiku-5", provider: "anthropic",
        cwd: "/home/dev/src/quill", pane: "w2:p26",
        cpu: 4.94, pss: 505413632, swap: 57424137, stall: 18.0, ioBound: true,
        pending: false, ctx: 35.0, tokensIn: 1610000, tokensOut: 30000, spend30: 21625,
        burn: 432500, ctxTokens: 70000, window: 200000, windowInferred: false, cacheHit: 0.932, reread: 0.347, rec: "LOOP",
        reasons: [{ kind: "loop", repeats: 4 }],
        procs: [
          [50160, "claude", "S", 0.38, 204472320, 0],
          [50161, "node", "S", 2.65, 22020096, 2065197],
          [50162, "bash", "S", 0.0, 30408704, 13679001],
          [50163, "cargo", "S", 0.06, 19922944, 1528798],
          [50164, "rustc", "R", 0.0, 26214400, 3537093],
          [50165, "rustc", "S", 0.6, 25165824, 6776630],
          [50166, "rustc", "S", 0.49, 35651584, 721548],
          [50167, "rg", "S", 0.14, 55574528, 523116],
          [50168, "rg", "S", 0.0, 48234496, 19146040],
          [50169, "cargo", "S", 0.62, 37748736, 9446714]
        ]
      }
    ]
  };

  const AGENTS = { claude: "Claude Code", codex: "Codex", pi: "Pi", gemini: "Gemini CLI", herdr: "Herdr" };
  const STATES = { waiting: "Waiting", busy: "Busy", idle: "Idle", mux: "Multiplexer" };
  const RECS = { CONTINUAR: "OK", COMPACTAR: "COMPACT", HANDOFF: "HANDOFF", OCIOSA: "IDLE", LOOP: "LOOP" };
  const REC_ADVICE = {
    CONTINUAR: "No limit is crossed. Keep going.",
    COMPACTAR: "Compact the context before the next long task.",
    HANDOFF: "Write a handoff and continue in a new session.",
    OCIOSA: "Nothing is happening here. Close it if the work is done.",
    LOOP: "Check on it: the agent may be stuck."
  };
  const SESSION_CEILING = 40; // the app's fixed gauge ceiling, session_gauge.rs
  const CTX_HIGH = 75; // context_gauge.rs, WARN_PCT
  const HEAT_BOUNDS = [1000, 5000, 20000]; // weighted tokens per minute, spend.rs
  const MIB = 1024 ** 2;
  const GIB = 1024 ** 3;

  const machine = SNAPSHOT.machine;
  const sessions = SNAPSHOT.sessions.map((s) => ({
    ...s,
    state: s.role === "multiplexer" ? "mux" : s.status === "blocked" ? "waiting" : s.status,
    mem: s.pss + s.swap
  }));
  const byPid = new Map(sessions.map((s) => [s.pid, s]));
  const sum = (list, of) => list.reduce((total, item) => total + of(item), 0);
  for (const s of sessions) s.perMin = s.spend30 === null ? null : s.spend30 / 30;
  const maxPerMin = Math.max(...sessions.map((s) => s.perMin ?? 0));
  const maxMem = Math.max(...sessions.map((s) => s.mem));

  const plural = (n, word, many = `${word}s`) => `${n} ${n === 1 ? word : many}`;
  const gib = (bytes) => (bytes / GIB).toFixed(1);
  const mem = (bytes) => (bytes >= GIB ? `${(bytes / GIB).toFixed(2)} GiB` : `${(bytes / MIB).toFixed(bytes < 10 * MIB ? 1 : 0)} MiB`);
  const human = (n) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${(n / 1e3).toFixed(1)}k` : String(Math.round(n)));
  const pct = (fraction, digits = 0) => `${(fraction * 100).toFixed(digits)}%`;

  const missing = (s) => {
    if (s.role === "multiplexer") return "Herdr hosts terminals. It is not an agent, so it has no transcript.";
    if (s.pending) return "The transcript was still being read when this snapshot was taken.";
    return "No transcript: the spend and context of this session are unknown.";
  };

  const reasonText = (r) => {
    switch (r.kind) {
      case "contexto_alto": return `The context is ${r.ctx_pct.toFixed(0)}% full. The limit is ${r.limite_pct}%.`;
      case "releitura": return `${pct(r.share)} of its spend goes to re-reading context it already has. The limit is ${pct(r.limite)}. Each turn re-reads ${human(r.turno)} weighted tokens, so a new session pays for itself in ${r.payback} turns.`;
      case "handoff_velho": return `The last handoff is ${(r.age_min / 60).toFixed(0)} hours old.`;
      case "ociosa": return `No activity for ${r.idle_min.toFixed(1)} minutes.`;
      case "loop": return `The agent repeated the same tool call ${r.repeats} times.`;
      default: return r.kind;
    }
  };

  const heat = (perMin) => (perMin <= 0 ? 0 : 1 + HEAT_BOUNDS.filter((bound) => perMin >= bound).length);

  /* Squarified treemap (Bruls, Huizing and van Wijk, 2000), as in treemap.rs: rows
     go along the short side, and a tile joins while the worst ratio improves. */
  const squarify = (items, box) => {
    const total = sum(items, (item) => item.weight);
    if (!total || box.w <= 0 || box.h <= 0) return [];
    const scale = (box.w * box.h) / total;
    const out = [];
    let rest = { ...box };
    let row = [];

    const worst = (areas, side) => {
      const s = areas.reduce((a, b) => a + b, 0);
      return Math.max((side * side * Math.max(...areas)) / (s * s), (s * s) / (side * side * Math.min(...areas)));
    };
    const place = (last) => {
      const area = sum(row, (r) => r.area);
      const wide = rest.w >= rest.h;
      const side = wide ? rest.h : rest.w;
      const depth = last ? (wide ? rest.w : rest.h) : area / side;
      let at = 0;
      row.forEach((r, i) => {
        const length = i === row.length - 1 ? side - at : r.area / depth;
        out.push(wide
          ? { item: r.item, x: rest.x, y: rest.y + at, w: depth, h: length }
          : { item: r.item, x: rest.x + at, y: rest.y, w: length, h: depth });
        at += length;
      });
      rest = wide
        ? { x: rest.x + depth, y: rest.y, w: rest.w - depth, h: rest.h }
        : { x: rest.x, y: rest.y + depth, w: rest.w, h: rest.h - depth };
      row = [];
    };

    for (const item of items) {
      const area = item.weight * scale;
      const side = Math.min(rest.w, rest.h);
      const areas = row.map((r) => r.area);
      if (areas.length && worst([...areas, area], side) > worst(areas, side)) place(false);
      row.push({ item, area });
    }
    place(true);
    return out;
  };

  const heaviestFirst = (list, weight) =>
    list.map((s) => ({ s, weight: weight(s) })).filter((item) => item.weight > 0).sort((a, b) => b.weight - a.weight);

  const tokenRects = (list, box) => squarify(heaviestFirst(list, (s) => s.burn ?? 0), box);

  // Memory is nested: one block per state in a fixed order, sessions inside it.
  const memoryRects = (list, box) => {
    const groups = Object.keys(STATES)
      .map((state) => {
        const items = heaviestFirst(list.filter((s) => s.state === state), (s) => s.mem);
        return { items, weight: sum(items, (item) => item.weight) };
      })
      .filter((group) => group.weight > 0);
    return squarify(groups, box).flatMap((g) => squarify(g.item.items, g));
  };

  /* DOM helpers. Text always goes in as text nodes. */
  const SVG = "http://www.w3.org/2000/svg";
  const fill = (node, attrs, children) => {
    for (const [name, value] of Object.entries(attrs ?? {})) {
      if (value === null || value === undefined || value === false) continue;
      if (name === "on") for (const [type, handler] of Object.entries(value)) node.addEventListener(type, handler);
      else if (name === "style") for (const [prop, v] of Object.entries(value)) node.style.setProperty(prop, v);
      else node.setAttribute(name, value === true ? "" : value);
    }
    node.append(...children.flat().filter((child) => child !== null && child !== undefined && child !== false));
    return node;
  };
  const h = (tag, attrs, ...children) => fill(document.createElement(tag), attrs, children);
  const svg = (tag, attrs, ...children) => fill(document.createElementNS(SVG, tag), attrs, children);

  const glyph = (state) => svg("svg", { class: `ckp-glyph is-${state}`, viewBox: "0 0 12 12", width: 12, height: 12, "aria-hidden": "true" },
    state === "waiting" ? svg("path", { d: "M6 1 11.5 11H.5z", fill: "currentColor" })
      : state === "idle" ? svg("circle", { cx: 6, cy: 6, r: 4, fill: "none", stroke: "currentColor", "stroke-width": 2.4 })
        : state === "mux" ? svg("path", { d: "M1 1h4v4H1zM7 1h4v4H7zM1 7h4v4H1zM7 7h4v4H7z", fill: "currentColor" })
          : svg("circle", { cx: 6, cy: 6, r: 5, fill: "currentColor" }));

  const ring = (fraction, high) => svg("svg", { class: high ? "ckp-ring is-high" : "ckp-ring", viewBox: "0 0 36 36", width: 36, height: 36, "aria-hidden": "true" },
    svg("circle", { cx: 18, cy: 18, r: 15, class: "ckp-ring-track" }),
    svg("circle", { cx: 18, cy: 18, r: 15, class: "ckp-ring-value", pathLength: 100, "stroke-dasharray": `${fraction * 100} 100`, transform: "rotate(-90 18 18)" }));

  const pill = (s) => {
    if (!s.rec) return h("span", { class: "ckp-none", title: missing(s) }, "–");
    return h("span", { class: `ckp-pill rec-${RECS[s.rec].toLowerCase()}` }, RECS[s.rec]);
  };

  const bar = (value, max, swap) => h("span", { class: "ckp-bar", "aria-hidden": "true" },
    h("span", { class: "ckp-bar-fill", style: { width: `${Math.min(100, (value / max) * 100)}%` } },
      swap ? h("span", { class: "ckp-hatch", style: { width: `${(swap / value) * 100}%` } }) : null));

  // One snapshot holds no history: a dashed line at the 30-minute average, never a trend.
  const spark = (s) => {
    const y = 13 - (s.perMin / maxPerMin) * 11;
    return svg("svg", { class: "ckp-spark", viewBox: "0 0 48 16", width: 48, height: 16, "aria-hidden": "true" },
      svg("path", { d: `M1 ${y}H43`, class: "ckp-spark-line" }),
      svg("circle", { cx: 45, cy: y, r: 2 }));
  };

  /* State */
  const live = h("p", { class: "visually-hidden", role: "status" });
  const say = (text) => { live.textContent = text; };
  const ended = new Set();
  const checked = new Set();
  let sort = "spend";
  let agent = "all";
  let openPid = null;
  let returnTo = null;

  const present = () => sessions.filter((s) => !ended.has(s.pid));
  const idle = () => present().filter((s) => s.state === "idle").sort((a, b) => b.mem - a.mem);
  // Shares are of the sessions still present, so they always add up to 100%.
  const updateShares = () => {
    const total = sum(present(), (s) => s.spend30 ?? 0);
    for (const s of present()) s.share = s.spend30 === null ? null : total ? s.spend30 / total : 0;
  };

  /* Header bar */
  const radios = (legend, name, options, current, onChange) => h("fieldset", { class: "ckp-seg" },
    h("legend", { class: "visually-hidden" }, legend),
    options.map(([value, text]) => h("label", null,
      h("input", { type: "radio", name, value, checked: value === current, on: { change: () => onChange(value) } }),
      h("span", null, text))));

  const tab = (name, text) => h("button", {
    type: "button", role: "tab", id: `ckp-tab-${name}`, "aria-controls": `ckp-panel-${name}`,
    on: {
      click: () => showTab(name),
      keydown: (event) => {
        if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
        event.preventDefault();
        const other = name === "sessions" ? "reclaim" : "sessions";
        showTab(other);
        tabs[other].focus();
      }
    }
  }, text);
  const tabs = { sessions: tab("sessions", "Sessions"), reclaim: tab("reclaim", "Reclaim") };

  const subtitle = h("span");
  const renderSubtitle = () => {
    const agents = present().filter((s) => s.role === "agent");
    subtitle.textContent = `${plural(agents.length, "session")} · ${sum(present(), (s) => s.procs.length)} of ${machine.processes} processes`;
  };
  const header = h("div", { class: "ckp-header" },
    h("div", { class: "ckp-tabs", role: "tablist", "aria-label": "Cockpit views" }, tabs.sessions, tabs.reclaim),
    h("p", { class: "ckp-title" }, h("strong", null, "AgentCenter"), subtitle),
    h("div", { class: "ckp-header-end" },
      h("span", { class: "ckp-recorded" }, "Synthetic fixture"),
      radios("Theme of the demo window", "ckp-theme", [["system", "System"], ["dark", "Dark"], ["light", "Light"]], "system", (value) => {
        root.dataset.theme = value;
      })));

  /* Machine strip: always the snapshot, whatever is ended in the demo. */
  const memUsed = machine.memTotal - machine.memAvailable;
  const swapUsed = machine.swapTotal - machine.swapFree;
  const agentSessions = sessions.filter((s) => s.role === "agent");
  const fullest = agentSessions.reduce((a, b) => ((b.ctx ?? -1) > (a.ctx ?? -1) ? b : a));
  const metric = (name, value, detail, meter) => h("dl", { class: "ckp-metric" },
    h("dt", null, name), h("dd", null, h("strong", null, value), meter, h("span", null, detail)));
  const gauge = (name, value, fraction, high) => h("div", { class: "ckp-gauge" },
    h("dl", null, h("dt", null, name), h("dd", null, value)), ring(fraction, high));
  const strip = h("div", { class: "ckp-strip", role: "group", "aria-label": "Machine metrics" },
    metric("CPU", `${machine.cpu}%`, `${machine.cores} cores · load ${machine.load1}`, bar(machine.cpu, 100)),
    metric("RAM", `${gib(memUsed)} GiB`, `${gib(memUsed)} / ${gib(machine.memTotal)} GiB · ${pct(memUsed / machine.memTotal)} used`, bar(memUsed, machine.memTotal)),
    metric("Swap", `${gib(swapUsed)} GiB`, `${gib(swapUsed)} / ${gib(machine.swapTotal)} GiB · ${pct(swapUsed / machine.swapTotal)} used`, bar(swapUsed, machine.swapTotal)),
    metric("Memory stall", `${machine.stallFull.toFixed(1)}%`, `PSI full, 10 s · some ${machine.stallSome}%`, bar(machine.stallFull, 100)),
    h("div", { class: "ckp-gauges" },
      gauge("Sessions", `${agentSessions.length} of ${SESSION_CEILING}`, agentSessions.length / SESSION_CEILING, false),
      gauge("Context", `${fullest.ctx.toFixed(0)}% · ${fullest.name}`, fullest.ctx / 100, fullest.ctx >= CTX_HIGH)));

  /* Status row */
  const statusRow = h("div", { class: "ckp-status" });
  const chip = (s, label) => h("button", { type: "button", class: "ckp-chip", "data-pid": s.pid, on: { click: (event) => openDetail(s.pid, event.currentTarget) } },
    glyph(s.state), h("span", null, h("b", null, label), ` ${s.name} · ${RECS[s.rec]}`));
  const renderStatus = () => {
    const waiting = present().filter((s) => s.state === "waiting");
    const loops = present().filter((s) => s.rec === "LOOP");
    const free = idle();
    statusRow.replaceChildren(
      ...waiting.map((s) => chip(s, "Waiting")),
      ...loops.map((s) => chip(s, "Loop")),
      h("button", { type: "button", class: "ckp-reclaim-cta", on: { click: () => { showTab("reclaim"); tabs.reclaim.focus(); } } },
        free.length ? `Reclaim ${gib(sum(free, (s) => s.mem))} GiB from ${free.length} idle` : "No idle sessions left"));
  };

  /* Maps */
  const maps = {};
  const makeMap = (name, title, rects, describe) => {
    const canvas = h("div", { class: "ckp-map-area", role: "group", "aria-label": `${title} map` });
    const caption = h("span");
    const legend = h("p", { class: "ckp-legend" });
    const tiles = new Map();
    const layout = () => {
      const box = { x: 0, y: 0, w: canvas.clientWidth, h: canvas.clientHeight };
      for (const { item, x, y, w, h: height } of rects(present(), box)) {
        const tile = tiles.get(item.s.pid);
        if (!tile) continue;
        const [left, top] = [Math.round(x), Math.round(y)];
        const [width, tall] = [Math.round(x + w) - left - 2, Math.round(y + height) - top - 2];
        for (const [prop, value] of Object.entries({ left, top, width, height: tall })) tile.style[prop] = `${Math.max(0, value)}px`;
        tile.classList.toggle("no-label", width < 54 || tall < 30);
        tile.classList.toggle("no-value", width < 92 || tall < 50);
        tile.classList.toggle("two-lines", tall >= 72 && width >= 112);
      }
    };
    const render = () => {
      tiles.clear();
      for (const { item } of rects(present(), { x: 0, y: 0, w: 100, h: 100 })) {
        const s = item.s;
        const { value, tone, extra } = describe(s);
        tiles.set(s.pid, h("button", {
          type: "button", class: `ckp-tile ${tone}`, "data-pid": s.pid,
          title: `${s.name}\n${value}`, "aria-label": `${s.name}, ${STATES[s.state].toLowerCase()}, ${value}. Open details`,
          on: { click: (event) => openDetail(s.pid, event.currentTarget) }
        }, extra, h("span", { class: "ckp-tile-name" }, glyph(s.state), h("span", null, s.name)), h("span", { class: "ckp-tile-value" }, value)));
      }
      canvas.replaceChildren(...tiles.values());
      layout();
    };
    maps[name] = { canvas, caption, legend, render, layout };
    return h("section", { class: `ckp-map is-${name}`, "aria-label": title },
      h("h3", null, title, caption), canvas, legend);
  };

  const tokensMap = makeMap("tokens", "Tokens", tokenRects, (s) => ({ value: `${human(s.burn)} tok`, tone: `heat-${heat(s.perMin)}` }));
  const memoryMap = makeMap("memory", "Memory", memoryRects, (s) => ({
    value: mem(s.mem),
    tone: `is-${s.state}`,
    extra: h("span", { class: "ckp-hatch", "aria-hidden": "true", style: { height: `${(s.swap / s.mem) * 100}%` } })
  }));
  maps.tokens.legend.append(
    h("span", { class: "ckp-heat", "aria-hidden": "true" }, [0, 1, 2, 3, 4].map((bin) => h("i", { class: `heat-${bin}` }))),
    "Area: weighted tokens since start. Colour: spend per minute over 30 min.");
  maps.memory.legend.append(
    ...Object.entries(STATES).map(([state, text]) => h("span", null, glyph(state), text)),
    h("span", null, h("i", { class: "ckp-swatch is-idle" }, h("span", { class: "ckp-hatch" })), "Swapped out"),
    h("span", null, "Area: PSS + swap"));

  const mapRow = h("div", { class: "ckp-maps", "data-map": "tokens" }, tokensMap, memoryMap);
  const mapSwitch = h("div", { class: "ckp-map-switch" },
    radios("Map to show", "ckp-map", [["tokens", "Tokens"], ["memory", "Memory"]], "tokens", (value) => {
      mapRow.dataset.map = value;
      maps[value].layout();
    }));
  const renderMaps = () => {
    const withTokens = present().filter((s) => s.burn);
    const agents = present().filter((s) => s.role === "agent");
    const muxes = present().length - agents.length;
    maps.tokens.caption.textContent = ` · ${human(sum(withTokens, (s) => s.burn))} weighted tokens across ${plural(withTokens.length, "session")}`;
    maps.memory.caption.textContent = ` · ${gib(sum(present(), (s) => s.mem))} GiB held by ${plural(agents.length, "session")} and ${plural(muxes, "multiplexer")}`;
    maps.tokens.render();
    maps.memory.render();
  };

  /* Session list */
  const SORTS = {
    spend: ["30-min spend", (s) => s.spend30],
    memory: ["Memory", (s) => s.mem],
    cpu: ["CPU", (s) => s.cpu],
    context: ["Context", (s) => s.ctx]
  };
  const listTitle = h("h3");
  const listHead = h("div", { class: "ckp-row ckp-list-head", "aria-hidden": "true" });
  const list = h("ul", { class: "ckp-list" });
  const visibleRows = () => {
    const value = SORTS[sort][1];
    return present()
      .filter((s) => agent === "all" || s.agent === agent)
      .sort((a, b) => (value(b) ?? -1) - (value(a) ?? -1) || b.mem - a.mem);
  };
  const row = (s) => {
    const unknown = missing(s);
    const byMemory = sort === "memory";
    const cpu = `${s.cpu.toFixed(0)}%`;
    const label = [
      s.name, AGENTS[s.agent], STATES[s.state].toLowerCase(),
      s.rec ? `recommendation ${RECS[s.rec]}` : null,
      s.share === null ? unknown : `${pct(s.share)} of the 30-minute spend, ${human(s.perMin)} tokens a minute, context ${s.ctx.toFixed(0)}%`,
      `CPU ${cpu} of one core`, `memory ${mem(s.mem)}`
    ].filter(Boolean).join(", ");
    return h("li", null, h("button", { type: "button", class: "ckp-row", "data-pid": s.pid, "aria-label": label, on: { click: (event) => openDetail(s.pid, event.currentTarget) } },
      h("span", { class: "c-name" }, glyph(s.state), h("span", { class: "ckp-name", title: s.name }, s.name), pill(s)),
      s.share === null
        ? h("span", { class: "c-share" }, h("span", { class: "ckp-none", title: unknown }, "–"))
        : h("span", { class: "c-share", title: `${human(s.perMin)} weighted tokens a minute, averaged over 30 minutes` }, spark(s), h("span", null, pct(s.share))),
      s.ctx === null
        ? h("span", { class: "c-ctx" }, h("span", { class: "ckp-none", title: unknown }, "–"))
        : h("span", { class: s.ctx >= CTX_HIGH ? "c-ctx is-high" : "c-ctx" }, `${s.ctx.toFixed(0)}%`),
      h("span", { class: `c-bar is-${s.state}` }, byMemory ? bar(s.mem, maxMem, s.swap) : bar(s.cpu, 100)),
      h("span", { class: "c-cpu" }, cpu),
      h("span", { class: "c-mem" }, mem(s.mem))));
  };
  const renderList = () => {
    const rows = visibleRows();
    listTitle.textContent = `Sessions by ${sort === "cpu" ? "CPU" : SORTS[sort][0].toLowerCase()}`;
    listHead.replaceChildren(...[["c-name", "Session"], ["c-share", "30-min share"], ["c-ctx", "Context"], ["c-bar", sort === "memory" ? "PSS + swap" : "CPU, one core"], ["c-cpu", "CPU"], ["c-mem", "Memory"]]
      .map(([name, text]) => h("span", { class: name }, text)));
    list.replaceChildren(...(rows.length ? rows.map(row) : [h("li", { class: "ckp-empty" }, "No session of this agent is left. Reset the demo on the Reclaim page.")]));
  };
  const select = (label, options, onChange) => h("label", { class: "ckp-select" }, h("span", null, label),
    h("select", { on: { change: (event) => onChange(event.target.value) } }, options.map(([value, text]) => h("option", { value }, text))));
  const controls = h("div", { class: "ckp-list-controls" },
    select("Sort", Object.entries(SORTS).map(([value, [text]]) => [value, text]), (value) => {
      sort = value;
      renderList();
      say(`${listTitle.textContent}. First: ${visibleRows()[0]?.name ?? "none"}.`);
    }),
    select("Agent", [["all", "All agents"], ...Object.entries(AGENTS)], (value) => {
      agent = value;
      renderList();
      say(`${plural(visibleRows().length, "row")} shown.`);
    }));

  const overview = h("div", { class: "ckp-overview" }, statusRow, mapSwitch, mapRow,
    h("div", { class: "ckp-list-bar" }, listTitle, controls), listHead, list,
    h("p", { class: "ckp-note" }, "A single snapshot has no minute-by-minute history, so the dashed line marks each session's 30-minute average, not a trend. A dash means the figure is unknown."));

  /* Session detail */
  const detail = h("div", { class: "ckp-detail", hidden: true });
  const facts = (pairs) => h("dl", { class: "ckp-facts" }, pairs.map(([name, value, title]) => h("div", null, h("dt", null, name), h("dd", { title }, value))));
  const renderDetail = (s) => {
    const unknown = missing(s);
    const known = (value, show) => (value === null ? ["–", unknown] : [show(value)]);
    const procs = [...s.procs].sort((a, b) => b[4] + b[5] - a[4] - a[5]);
    const top = procs[0][4] + procs[0][5];
    const control = (text) => h("button", { type: "button", class: "ckp-button", "aria-disabled": "true", "aria-describedby": "ckp-control-note",
      on: { click: () => say(`${text} is off in this demo. The desktop app asks for confirmation before it acts.`) } }, text);
    const heading = h("h3", { tabindex: "-1" }, s.name);
    detail.replaceChildren(
      h("button", { type: "button", class: "ckp-button ckp-back", on: { click: () => closeDetail(true) } }, h("span", { "aria-hidden": "true" }, "‹ "), "Back to sessions"),
      h("div", { class: "ckp-detail-head" }, glyph(s.state), heading,
        h("span", { class: `ckp-state is-${s.state}` }, STATES[s.state]), s.rec ? pill(s) : null),
      facts([
        ["Agent", AGENTS[s.agent]],
        ["Model", s.model ?? "–", s.model ? null : "The snapshot has no model for this row."],
        ["PID", String(s.pid)],
        ["Folder", s.cwd],
        ["Herdr pane", s.pane ?? "–", s.pane ? null : "Herdr itself does not run in a pane."],
        ["CPU", `${s.cpu.toFixed(1)}% of one core`],
        ["Memory", `${mem(s.pss)} PSS + ${mem(s.swap)} swap`],
        ["I/O stall", `${s.stall.toFixed(0)}%${s.ioBound ? ", flagged as I/O-bound" : ""}`]
      ]),
      h("div", { class: "ckp-detail-grid" },
        h("section", null, h("h4", null, "Context and tokens"),
          s.ctx === null
            ? h("p", { class: "ckp-note" }, unknown)
            : h("div", { class: s.ctx >= CTX_HIGH ? "ckp-context is-high" : "ckp-context" }, bar(s.ctx, 100),
              h("p", null, h("strong", null, `${s.ctx}%`), ` · ${human(s.ctxTokens)} of ${human(s.window)} tokens${s.windowInferred ? " (window size inferred)" : ""}`)),
          facts([
            ["Tokens in", ...known(s.tokensIn, human)],
            ["Tokens out", ...known(s.tokensOut, human)],
            ["Cache hit", ...known(s.cacheHit, (v) => pct(v, 1))],
            ["Re-read share", ...known(s.reread, (v) => pct(v, 1))],
            ["Spend, 30 min", ...known(s.spend30, (v) => `${human(v)} weighted`)],
            ["Spend since start", ...known(s.burn, (v) => `${human(v)} weighted`)]
          ])),
        h("section", null, h("h4", null, "Recommendation"),
          s.rec
            ? [h("p", { class: "ckp-advice" }, pill(s), REC_ADVICE[s.rec]), s.reasons.length ? h("ul", { class: "ckp-reasons" }, s.reasons.map((r) => h("li", null, reasonText(r)))) : null]
            : h("p", { class: "ckp-note" }, `No recommendation. ${unknown}`),
          s.role === "agent"
            ? [h("div", { class: "ckp-controls" }, control("Suspend"), control("End")),
              h("p", { class: "ckp-note", id: "ckp-control-note" }, "Off in this demo. The desktop app sends these signals to the whole session, and always asks you to confirm first.")]
            : h("p", { class: "ckp-note" }, "Suspend and End apply to agent sessions only."))),
      h("table", { class: "ckp-procs" },
        h("caption", null, `${plural(procs.length, "process", "processes")}, largest memory first`),
        h("thead", null, h("tr", null, ["Process", "PID", "CPU", "PSS", "Swap"].map((text) => h("th", { scope: "col" }, text)))),
        h("tbody", null, procs.map(([pid, comm, , cpu, pss, swap]) => h("tr", null,
          h("th", { scope: "row" }, comm, h("span", { class: `is-${s.state}` }, bar(pss + swap, top, swap))),
          h("td", null, String(pid)), h("td", null, `${cpu.toFixed(1)}%`), h("td", null, mem(pss)), h("td", null, swap ? mem(swap) : "0"))))));
    return heading;
  };
  const scrollToTop = () => {
    if (root.getBoundingClientRect().top < 0) root.scrollIntoView({ block: "start" });
  };
  const openDetail = (pid, from) => {
    returnTo = { pid, where: from.className.split(" ")[0], map: from.closest(".ckp-map")?.className };
    showTab("sessions");
    openPid = pid;
    const heading = renderDetail(byPid.get(pid));
    overview.hidden = true;
    detail.hidden = false;
    heading.focus({ preventScroll: true });
    scrollToTop();
    say(`Details of ${byPid.get(pid).name}.`);
  };
  const closeDetail = (restoreFocus) => {
    if (openPid === null) return;
    openPid = null;
    detail.hidden = true;
    overview.hidden = false;
    layoutMaps();
    if (!restoreFocus) return;
    const scope = returnTo.map ? overview.querySelector(`.${returnTo.map.split(" ").join(".")}`) : overview;
    // The place it was opened from may be gone or hidden now, as a map is below 760 px.
    const visible = (node) => node && node.isConnected && node.getClientRects().length > 0;
    const target = [
      scope.querySelector(`.${returnTo.where}[data-pid="${returnTo.pid}"]`),
      list.querySelector(`.ckp-row[data-pid="${returnTo.pid}"]`)
    ].find(visible) ?? tabs.sessions;
    target.focus();
    say("Back to sessions.");
  };

  /* Reclaim */
  const reclaimTitle = h("h3", { tabindex: "-1" });
  const reclaimList = h("ul", { class: "ckp-reclaim-list" });
  const counter = h("p", { class: "ckp-counter" });
  const endButton = h("button", { type: "button", class: "ckp-button is-danger", on: { click: () => askToEnd() } }, "End selected");
  const confirm = h("div", { class: "ckp-confirm", role: "group", "aria-labelledby": "ckp-confirm-text", hidden: true });
  const result = h("p", { class: "ckp-result", hidden: true });
  const resetButton = h("button", { type: "button", class: "ckp-button", on: { click: () => reset() } }, "Reset demo");
  const selected = () => idle().filter((s) => checked.has(s.pid));
  const updateSelection = () => {
    const picked = selected();
    counter.textContent = `Selected: ${picked.length} of ${idle().length} · ${picked.length ? mem(sum(picked, (s) => s.mem)) : "0 MiB"}`;
    endButton.disabled = picked.length === 0;
    confirm.hidden = true;
  };
  const renderReclaim = () => {
    const free = idle();
    reclaimTitle.textContent = free.length
      ? `${plural(free.length, "idle session")} ${free.length === 1 ? "holds" : "hold"} ${gib(sum(free, (s) => s.mem))} GiB`
      : "No idle sessions";
    reclaimList.replaceChildren(...(free.length ? free.map((s) => h("li", null, h("label", { "data-pid": s.pid },
      h("input", { type: "checkbox", checked: checked.has(s.pid), on: {
        change: (event) => {
          if (event.target.checked) checked.add(s.pid); else checked.delete(s.pid);
          updateSelection();
          say(counter.textContent);
        }
      } }),
      h("span", { class: "ckp-reclaim-name" }, h("span", null, glyph(s.state), h("b", null, s.name)),
        h("small", null, `${AGENTS[s.agent]} · pid ${s.pid} · ${plural(s.procs.length, "process", "processes")}`)),
      h("span", { class: "c-bar is-idle" }, bar(s.mem, maxMem, s.swap)),
      h("span", { class: "ckp-reclaim-mem" }, h("b", null, mem(s.mem)), h("small", null, `PSS ${mem(s.pss)} + swap ${mem(s.swap)}`)))))
      : [h("li", { class: "ckp-empty" }, "Every session left is working or waiting for you.")]));
    updateSelection();
  };
  const askToEnd = () => {
    const picked = selected();
    if (!picked.length) return;
    const cancel = h("button", { type: "button", class: "ckp-button", on: { click: () => cancelEnd() } }, "Cancel");
    confirm.replaceChildren(
      h("p", { id: "ckp-confirm-text" }, h("strong", null, `End ${plural(picked.length, "session")}?`),
        ` ${picked.map((s) => s.name).join(", ")}: ${plural(sum(picked, (s) => s.procs.length), "process", "processes")}, holding ${mem(sum(picked, (s) => s.mem))}. This is a simulation. Nothing on your computer is touched.`),
      h("div", null, cancel, h("button", { type: "button", class: "ckp-button is-danger", on: { click: () => end(picked) } }, `End ${plural(picked.length, "session")}`)));
    confirm.hidden = false;
    cancel.focus();
  };
  const cancelEnd = () => {
    confirm.hidden = true;
    endButton.focus();
    say("Cancelled. No session was ended.");
  };
  const showResult = (text) => {
    result.textContent = text;
    result.hidden = !text;
  };
  const end = (picked) => {
    for (const s of picked) {
      ended.add(s.pid);
      checked.delete(s.pid);
    }
    renderAll();
    const text = `Simulated: ended ${plural(picked.length, "session")} holding ${mem(sum(picked, (s) => s.mem))}. The machine strip keeps the snapshot's values.`;
    showResult(text);
    say(text);
    resetButton.focus();
  };
  const reset = () => {
    ended.clear();
    checked.clear();
    renderAll();
    showResult("");
    say("Demo reset. All sessions are back.");
  };

  /* Panels */
  const panels = {
    sessions: h("div", { id: "ckp-panel-sessions", role: "tabpanel", "aria-labelledby": "ckp-tab-sessions" }, overview, detail),
    reclaim: h("div", { id: "ckp-panel-reclaim", role: "tabpanel", "aria-labelledby": "ckp-tab-reclaim", class: "ckp-reclaim" },
      reclaimTitle,
      h("p", { class: "ckp-note" }, "Largest RAM and swap first. Check the sessions to end."),
      reclaimList, confirm, result,
      h("div", { class: "ckp-actionbar" }, counter, resetButton, endButton))
  };
  // Every tab change leaves Session Detail, so an ended session never comes back with its tab.
  const showTab = (name) => {
    closeDetail(false);
    for (const key of Object.keys(tabs)) {
      const on = key === name;
      tabs[key].setAttribute("aria-selected", String(on));
      tabs[key].tabIndex = on ? 0 : -1;
      panels[key].hidden = !on;
    }
    confirm.hidden = true;
    layoutMaps();
  };
  const layoutMaps = () => { maps.tokens.layout(); maps.memory.layout(); };
  const renderAll = () => { updateShares(); renderSubtitle(); renderStatus(); renderMaps(); renderList(); renderReclaim(); };

  // One session under the pointer or the focus lights up in both maps and the list.
  let hot = null;
  const highlight = (pid) => {
    if (pid === hot) return;
    hot = pid;
    for (const node of root.querySelectorAll("[data-pid]")) node.classList.toggle("is-hot", node.dataset.pid === pid);
  };
  const pidOf = (target) => target.closest?.("[data-pid]")?.dataset.pid ?? null;
  root.addEventListener("pointerover", (event) => highlight(pidOf(event.target)));
  root.addEventListener("pointerleave", () => highlight(null));
  root.addEventListener("focusin", (event) => highlight(pidOf(event.target)));
  root.addEventListener("focusout", (event) => { if (!root.contains(event.relatedTarget)) highlight(null); });

  root.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    if (!confirm.hidden) cancelEnd();
    else if (openPid !== null && !panels.sessions.hidden) closeDetail(true);
    else return;
    event.preventDefault();
  });

  root.replaceChildren(header, strip, panels.sessions, panels.reclaim, live);
  showTab("sessions");
  renderAll();
  new ResizeObserver(layoutMaps).observe(mapRow);
})();
