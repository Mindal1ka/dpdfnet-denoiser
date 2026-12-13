const enabled = $("#enabled");
const mics = new MicList($("#mics"), false);
$("#nomics .mic-ico").innerHTML = ICON.mic;

function render(st) {
  document.body.classList.toggle("on", st.enabled);
  enabled.checked = st.enabled;
  setPill($("#pill"), st);
  $("#sub").textContent = heroText(st, true);
  mics.update(st);
  $("#nomics").style.display = st.mics.length ? "none" : "";
  $(".section-title").style.display = st.mics.length ? "" : "none";
  document.querySelectorAll("#model button").forEach(b => b.classList.toggle("on", b.dataset.m === st.model));
  const err = $("#err");
  err.style.display = st.error ? "block" : "none";
  err.textContent = st.error || "";
  $("#lat").textContent = st.enabled ? `Задержка ${Math.round(st.latency_ms)} мс` : "Без задержки";
  const cpu = st.enabled && st.cpu_pct > 0;
  $("#cpu").textContent = cpu ? `Процессор ${st.cpu_pct < 10 ? st.cpu_pct.toFixed(1) : Math.round(st.cpu_pct)}%` : "";
  $("#sep").style.display = cpu ? "" : "none";
}

(function frame() { mics.tick(); requestAnimationFrame(frame); })();
const refresh = poll(render, 80);

// the window follows the content height, anchored above the taskbar
let lastH = 0;
new ResizeObserver(() => {
  const h = Math.ceil($("#wrap").getBoundingClientRect().height);
  if (Math.abs(h - lastH) >= 1) { lastH = h; invoke("flyout_height", { height: h }); }
}).observe($("#wrap"));

enabled.addEventListener("change", () => invoke("set_enabled", { enabled: enabled.checked }).then(refresh));
document.querySelectorAll("#model button").forEach(b =>
  b.addEventListener("click", () => invoke("set_model", { model: b.dataset.m }).then(refresh)));
$("#open").addEventListener("click", () => invoke("open_main"));
$("#manage").addEventListener("click", () => invoke("open_devices"));
$("#pick").addEventListener("click", () => invoke("open_devices"));
document.addEventListener("keydown", e => { if (e.key === "Escape") T.window.getCurrentWindow().hide(); });

// replay the entrance animation each time the flyout opens
listen("flyout-shown", () => {
  const w = $("#wrap"); w.classList.remove("rise"); void w.offsetWidth; w.classList.add("rise");
  refresh();
});
listen("settings-changed", refresh);
