const mIn = new Meter($("#m-in")), mOut = new Meter($("#m-out"));
const mix = $("#mix"), enabled = $("#enabled");
let dragging = false, last = null, red = null;

function render(st) {
  last = st;
  document.body.classList.toggle("on", st.enabled);
  enabled.checked = st.enabled;
  setPill($("#pill"), st);
  const live = st.streams.filter(s => s.active);
  const s = loudest(st.streams);
  $("#sub").textContent = !st.enabled ? "Микрофон без обработки"
    : st.engine === "failed" ? "Движок не запустился"
    : live.length ? (live.length === 1 ? "Чистит звук микрофона" : `Чистит ${live.length} потока`)
    : "Начнёт работать, когда приложение откроет микрофон";
  if (!dragging) { mix.value = Math.round(st.mix * 100); sliderFill(mix); $("#mixv").textContent = mix.value + "%"; }
  document.querySelectorAll("#model button").forEach(b => b.classList.toggle("on", b.dataset.m === st.model));
  const err = $("#err");
  err.style.display = st.error ? "block" : "none";
  err.textContent = st.error || "";
  if (s && st.enabled && s.active) {
    mIn.set(s.in_db); mOut.set(s.out_db);
    // smoothed difference while there is signal to measure
    if (s.in_db > -70) { const d = s.in_db - s.out_db; red = red == null ? d : red + (d - red) * 0.08; }
    $("#red").firstChild.textContent = red == null ? "—" : `−${Math.max(0, red).toFixed(0)} дБ`;
    $("#cpu").textContent = s.max_ms ? `${s.max_ms.toFixed(1)} мс / 10 мс` : "";
  } else {
    mIn.set(-90); mOut.set(-90); red = null;
    $("#red").firstChild.textContent = "—";
    $("#cpu").textContent = "";
  }
  $("#lat").textContent = st.enabled ? `Задержка ${Math.round(st.latency_ms)} мс` : "Задержки нет";
}

(function frame() { mIn.tick(); mOut.tick(); requestAnimationFrame(frame); })();
const refresh = poll(render, 80);

enabled.addEventListener("change", () => invoke("set_enabled", { enabled: enabled.checked }).then(refresh));
mix.addEventListener("input", () => {
  dragging = true; sliderFill(mix); $("#mixv").textContent = mix.value + "%";
  invoke("set_mix", { mix: mix.value / 100 });
});
mix.addEventListener("change", () => { dragging = false; });
document.querySelectorAll("#model button").forEach(b =>
  b.addEventListener("click", () => invoke("set_model", { model: b.dataset.m }).then(refresh)));
$("#open").addEventListener("click", () => invoke("open_main"));
document.addEventListener("keydown", e => { if (e.key === "Escape") T.window.getCurrentWindow().hide(); });

// replay the entrance animation each time the flyout opens
listen("flyout-shown", () => {
  const w = $("#wrap"); w.classList.remove("rise"); void w.offsetWidth; w.classList.add("rise");
  refresh();
});
listen("settings-changed", refresh);
