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
