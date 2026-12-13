// Shared bits for both windows: backend calls, status polling, meters.
const T = window.__TAURI__;
const invoke = (cmd, args) => T.core.invoke(cmd, args);
const listen = (ev, f) => T.event.listen(ev, f);
const $ = (s, r = document) => r.querySelector(s);

// Windows 10 reports platformVersion < 13: no Mica/acrylic there, use solid backgrounds
navigator.userAgentData?.getHighEntropyValues(["platformVersion"]).then(v => {
  if (parseInt(v.platformVersion) < 13) document.documentElement.classList.add("legacy");
});

const MODEL = {
  dpdfnet2: { name: "Лёгкая", hint: "dpdfnet2 · ~1 мс на 10 мс звука" },
  dpdfnet8: { name: "Качество", hint: "dpdfnet8 · ~3 мс на 10 мс звука" },
};

function engineLabel(st) {
  if (!st.enabled) return ["Выключено", ""];
  switch (st.engine) {
    case "running": return st.mics.some(m => m.active) ? ["Работает", "ok"] : ["Ждёт микрофон", "warn"];
    case "waiting": return ["Ждёт микрофон", "warn"];
    case "starting": return ["Запуск…", "warn"];
    case "failed": return ["Ошибка", "bad"];
    default: return ["Остановлен", ""];
  }
}

function setPill(el, st) {
  const [text, cls] = engineLabel(st);
  el.className = "pill " + cls;
  el.innerHTML = `<i></i>${text}`;
  el.title = st.error || "";
}

// dB -> 0..1 for a -72..0 dB meter
const meterPos = db => Math.max(0, Math.min(1, (db + 72) / 72));

class Meter {
  constructor(el) { this.el = el; this.bar = $("b", el); this.txt = el.lastElementChild; this.v = 0; this.target = 0; this.db = -90; }
  set(db) { this.target = meterPos(db); this.db = db; }
  tick() {
    // fast attack, slow release, like a VU meter
    const k = this.target > this.v ? 0.5 : 0.12;
    this.v += (this.target - this.v) * k;
    const full = this.el.querySelector(".bar").clientWidth;
    this.bar.style.width = (this.v * 100).toFixed(1) + "%";
    this.bar.style.setProperty("--full", full + "px");
    this.txt.textContent = this.db <= -89 ? "—" : Math.round(this.db) + " дБ";
  }
}

function sliderFill(r) { r.style.setProperty("--fill", ((r.value - r.min) / (r.max - r.min)) * 100 + "%"); }

// Poll while the page is visible; `onStatus` receives every status.
function poll(onStatus, every = 100) {
  let timer = null, busy = false;
  const run = async () => {
    if (busy) return; busy = true;
    try { onStatus(await invoke("get_status")); } catch (e) { console.error(e); }
    busy = false;
  };
  const start = () => { if (!timer) { run(); timer = setInterval(run, every); } };
  const stop = () => { clearInterval(timer); timer = null; };
  document.addEventListener("visibilitychange", () => (document.hidden ? stop() : start()));
  if (!document.hidden) start();
  return run;
}

const esc = s => String(s).replace(/[&<>"]/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
const plural = (n, [one, few, many]) => {
  const d = n % 10, h = n % 100;
  return d === 1 && h !== 11 ? one : d >= 2 && d <= 4 && (h < 12 || h > 14) ? few : many;
};

const ICON = {
  mic: `<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><rect x="7" y="2.5" width="6" height="10" rx="3"/><path d="M4.5 9.5a5.5 5.5 0 0 0 11 0M10 15v2.5"/></svg>`,
  laptop: `<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="4" width="12" height="8.5" rx="1.4"/><path d="M2.5 15.5h15"/><circle cx="10" cy="8.2" r="1.1" fill="currentColor" stroke="none"/></svg>`,
};

// One microphone, as a card that is updated in place (so sliders and switches keep their state).
class MicCard {
  constructor(m, wide) {
    this.id = m.id; this.wide = wide; this.red = null; this.vIn = 0; this.vOut = 0; this.tIn = 0; this.tOut = 0;
    const el = this.el = document.createElement("div");
    el.className = "mic";
    el.innerHTML = `
      <div class="mic-head">
        <div class="mic-ico">${m.builtin ? ICON.laptop : ICON.mic}<i class="halo"></i></div>
        <div class="grow">
          <div class="mic-name ellipsis"></div>
          <div class="mic-sub ellipsis"><i class="dot"></i><span></span></div>
        </div>
        <div class="mic-red num"></div>
        <label class="switch sm" title="Обработка этого микрофона"><input type="checkbox"><span></span></label>
      </div>
      <div class="dm" title="Серым — что слышит микрофон, цветом — что получают приложения"><i class="raw"></i><i class="clean"></i></div>
      <div class="mic-mix"><span>Сила</span><input type="range" min="0" max="100" step="1"><span class="num"></span></div>
      ${wide ? `<div class="mic-foot"></div>` : ""}`;
    this.sw = $(".switch input", el);
    this.range = $("input[type=range]", el);
    this.mixv = $(".mic-mix .num", el);
    this.sw.addEventListener("change", () => {
      el.classList.toggle("off", !this.sw.checked);
      invoke("set_mic", { id: this.id, enabled: this.sw.checked });
    });
    this.range.addEventListener("input", () => {
      this.dragging = true; sliderFill(this.range); this.mixv.textContent = this.range.value + "%";
      invoke("set_mic", { id: this.id, mix: this.range.value / 100 });
    });
    this.range.addEventListener("change", () => { this.dragging = false; });
  }

  update(m, st) {
    const el = this.el;
    $(".mic-name", el).textContent = m.name;
    const working = st.enabled && m.enabled && m.active;
    let sub;
    if (!st.enabled) sub = m.live ? "Используется, без обработки" : "Не используется";
    else if (!m.enabled) sub = m.live ? "Обработка выключена" : "Выключен";
    else if (m.active) sub = "Чистит звук" + (m.streams.length > 1 ? ` · ${m.streams.length} ${plural(m.streams.length, ["поток", "потока", "потоков"])}` : "");
    else if (m.live) sub = st.engine === "failed" ? "Движок не запустился" : "Подключается…";
    else sub = "Не используется";
    if (this.wide && m.kind) sub += ` · ${m.kind}`;
    $(".mic-sub span", el).textContent = sub;
    el.classList.toggle("off", !m.enabled || !st.enabled);
    el.classList.toggle("live", m.live);
    el.classList.toggle("working", working);
    if (!this.sw.matches(":active")) this.sw.checked = m.enabled;
    this.sw.disabled = !st.enabled;
    if (!this.dragging) { this.range.value = Math.round(m.mix * 100); sliderFill(this.range); this.mixv.textContent = this.range.value + "%"; }

    if (m.live) {
      this.tIn = meterPos(m.in_db);
      this.tOut = meterPos(working ? m.out_db : m.in_db);
    } else { this.tIn = this.tOut = 0; }
    if (working && m.in_db > -70) {
      const d = Math.max(0, m.in_db - m.out_db);
      this.red = this.red == null ? d : this.red + (d - this.red) * 0.08;
    } else if (!working) this.red = null;
    $(".mic-red", el).textContent = this.red == null || this.red < 0.5 ? "" : `−${this.red.toFixed(0)} дБ`;

    if (this.wide) {
      const chan = c => c === 1 ? "моно" : c === 2 ? "стерео" : c + " кан.";
      $(".mic-foot", el).innerHTML = m.streams.length
        ? m.streams.map(s => `<span class="chip" title="Поток #${s.slot + 1}"><b>${esc(s.mode)}</b> ${chan(s.channels)}
            <em>${s.active ? s.wet_pct.toFixed(1) + "% через шумодав" : "напрямую"}</em>
            ${s.active ? `<em title="Сколько времени движок тратит на каждые 10 мс звука">${s.avg_ms.toFixed(1)} мс на 10 мс</em>` : ""}${s.underruns ? `<em class="${this.fresh(s) ? "warn" : ""}" title="Сколько раз движок не успел и звук на мгновение прошёл без обработки. Несколько штук при открытии микрофона — норма.">пропусков: ${s.underruns}</em>` : ""}</span>`).join("")
        : `<span class="faint">Ни одно приложение сейчас не слушает этот микрофон.</span>`;
    }
  }

  // underruns that grew during the last 5 s (a few at stream start are expected)
  fresh(s) {
    this.ur = this.ur || new Map();
    const now = performance.now(), p = this.ur.get(s.slot);
    if (!p || s.underruns < p.n) { this.ur.set(s.slot, { n: s.underruns, t: p ? now : 0 }); return false; }
    if (s.underruns > p.n) { p.n = s.underruns; p.t = now; }
    return now - p.t < 5000 && p.t !== 0;
  }

  tick() {
    const k = (v, t) => v + (t - v) * (t > v ? 0.5 : 0.12);
    this.vIn = k(this.vIn, this.tIn); this.vOut = k(this.vOut, this.tOut);
    this.el.style.setProperty("--in", (this.vIn * 100).toFixed(1) + "%");
    this.el.style.setProperty("--out", (this.vOut * 100).toFixed(1) + "%");
    this.el.style.setProperty("--lvl", this.vOut.toFixed(3));
  }
}

// Keeps a container's mic cards in step with the status, adding/removing cards by id.
class MicList {
  constructor(root, wide) { this.root = root; this.wide = wide; this.cards = new Map(); }
  update(st) {
    const seen = new Set();
    st.mics.forEach((m, i) => {
      let c = this.cards.get(m.id);
      if (!c) { c = new MicCard(m, this.wide); this.cards.set(m.id, c); }
      if (this.root.children[i] !== c.el) this.root.insertBefore(c.el, this.root.children[i] || null);
      c.update(m, st); seen.add(m.id);
    });
    for (const [id, c] of this.cards) if (!seen.has(id)) { c.el.remove(); this.cards.delete(id); }
  }
  tick() { for (const c of this.cards.values()) c.tick(); }
}

function heroText(st, short) {
  const active = st.mics.filter(m => m.enabled && m.active);
  if (!st.enabled) return short ? "Микрофоны без обработки" : "Выключено: микрофоны работают как обычно, без задержки.";
  if (st.engine === "failed") return short ? "Движок не запустился" : "Движок не запустился: " + (st.error || "");
  if (!st.mics.length) return short ? "Не встроен ни в один микрофон" : "Шумодав ещё не встроен ни в один микрофон.";
  if (active.length === 1) return `Чистит ${active[0].name}`;
  if (active.length > 1) return `Чистит ${active.length} ${plural(active.length, ["микрофон", "микрофона", "микрофонов"])}`;
  return short ? "Включится, когда микрофон откроют" : "Включено. Начнёт работать, как только приложение откроет микрофон.";
}
