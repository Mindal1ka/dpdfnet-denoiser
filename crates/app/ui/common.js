// Shared bits for both windows: backend calls, status polling, meters.
const T = window.__TAURI__;
const invoke = (cmd, args) => T.core.invoke(cmd, args);
const listen = (ev, f) => T.event.listen(ev, f);
const $ = (s, r = document) => r.querySelector(s);

const MODEL = {
  dpdfnet2: { name: "Лёгкая", hint: "dpdfnet2 · ~1 мс на 10 мс звука" },
  dpdfnet8: { name: "Качество", hint: "dpdfnet8 · ~3 мс на 10 мс звука" },
};

function engineLabel(st) {
  if (!st.enabled) return ["Выключено", ""];
  switch (st.engine) {
    case "running": return st.streams.some(s => s.active) ? ["Работает", "ok"] : ["Ждёт микрофон", "warn"];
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

function loudest(streams) {
  // the stream to show on the meters: an active one with signal, else any
  return streams.slice().sort((a, b) => (b.active - a.active) || (b.in_db - a.in_db))[0];
}
