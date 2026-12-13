const mIn = new Meter($("#m-in")), mOut = new Meter($("#m-out"));
const mix = $("#mix"), enabled = $("#enabled");
let dragging = false, red = null;

// navigation
document.querySelectorAll("nav button").forEach(b => b.addEventListener("click", () => {
  document.querySelectorAll("nav button").forEach(x => x.classList.toggle("on", x === b));
  document.querySelectorAll(".page").forEach(p => {
    const on = p.id === b.dataset.p;
    p.classList.toggle("on", on);
    p.classList.toggle("rise", on);
  });
  if (b.dataset.p === "devices") loadDevices();
}));

function render(st) {
  $("#ver").textContent = "v" + st.version;
  $("#ver2").textContent = "v" + st.version;
  $("#hero").classList.toggle("on-state", st.enabled);
  enabled.checked = st.enabled;
  setPill($("#pill"), st);
  const live = st.streams.filter(s => s.active);
  $("#sub").textContent = !st.enabled ? "Выключено: микрофон работает как обычно, без задержки."
    : st.engine === "failed" ? "Ошибка движка: " + (st.error || "")
    : live.length ? "Включено. Приложения получают чистый звук."
    : "Включено. Начнёт работать, как только приложение откроет микрофон.";
  if (!dragging) { mix.value = Math.round(st.mix * 100); sliderFill(mix); $("#mixv").textContent = mix.value + "%"; }
  document.querySelectorAll("#model button").forEach(b => b.classList.toggle("on", b.dataset.m === st.model));
  $("#mhint").textContent = MODEL[st.model]?.hint || "";
  $("#autostart").checked = st.autostart;
  $("#lat").textContent = st.enabled ? Math.round(st.latency_ms) + " мс" : "0 мс";

  const s = loudest(st.streams);
  if (s && st.enabled && s.active) {
    mIn.set(s.in_db); mOut.set(s.out_db);
    if (s.in_db > -70) { const d = s.in_db - s.out_db; red = red == null ? d : red + (d - red) * 0.08; }
    $("#red").textContent = red == null ? "—" : `−${Math.max(0, red).toFixed(0)} дБ`;
  } else { mIn.set(-90); mOut.set(-90); red = null; $("#red").textContent = "—"; }

  $("#streams").innerHTML = st.streams.length ? st.streams.map(x => `<tr>
      <td>#${x.slot + 1}</td><td>${x.channels === 1 ? "моно" : x.channels === 2 ? "стерео" : x.channels}</td>
      <td>${x.active ? '<span class="badge ok">шумодав</span>' : '<span class="badge">напрямую</span>'}</td>
      <td class="num">${x.wet_pct.toFixed(1)}%</td><td class="num">${x.max_ms ? x.max_ms.toFixed(1) + " мс" : "—"}</td>
      <td class="num">${x.underruns}</td></tr>`).join("")
    : `<tr><td colspan="6" class="faint">Сейчас микрофон никто не использует.</td></tr>`;
}

(function frame() { mIn.tick(); mOut.tick(); requestAnimationFrame(frame); })();
const refresh = poll(render, 100);

enabled.addEventListener("change", () => invoke("set_enabled", { enabled: enabled.checked }).then(refresh));
mix.addEventListener("input", () => {
  dragging = true; sliderFill(mix); $("#mixv").textContent = mix.value + "%";
  invoke("set_mix", { mix: mix.value / 100 });
});
mix.addEventListener("change", () => { dragging = false; });
document.querySelectorAll("#model button").forEach(b =>
  b.addEventListener("click", () => invoke("set_model", { model: b.dataset.m }).then(refresh)));
$("#autostart").addEventListener("change", e => invoke("set_autostart", { on: e.target.checked }).catch(alert));
$("#log").addEventListener("click", () => invoke("open_log"));
$("#quit").addEventListener("click", () => invoke("quit"));
listen("settings-changed", refresh);

// devices
const MIC = `<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5"><rect x="7" y="2.5" width="6" height="10" rx="3"/><path d="M4.5 9.5a5.5 5.5 0 0 0 11 0M10 15v2.5"/></svg>`;
const esc = s => s.replace(/[&<>"]/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));

async function loadDevices() {
  const list = $("#devlist");
  try {
    const devs = await invoke("list_devices");
    list.innerHTML = devs.length ? devs.map(d => `
      <div class="card dev" style="margin-bottom:8px">
        ${MIC}
        <div class="grow">
          <div class="ellipsis"><b>${esc(d.name)}</b>${d.default ? '<span class="badge">по умолчанию</span>' : ""}${d.installed ? '<span class="badge ok">шумодав встроен</span>' : ""}</div>
          <div class="faint" style="font-size:12px">${d.composite ? "Драйвер со своими эффектами Windows 11: встраиваемся рядом с ними (экспериментально)" : "Обычный драйвер"}</div>
        </div>
        <button class="btn ${d.installed ? "" : "primary"}" data-id="${esc(d.id)}" data-c="${d.composite}" data-i="${d.installed}">${d.installed ? "Убрать" : "Встроить"}</button>
      </div>`).join("") : `<div class="card empty">Микрофоны не найдены.</div>`;
    list.querySelectorAll("button").forEach(b => b.addEventListener("click", () => toggleDevice(b)));
  } catch (e) { list.innerHTML = ""; $("#deverr").textContent = String(e); }
}

async function toggleDevice(b) {
  const installed = b.dataset.i === "true";
  b.disabled = true; b.textContent = installed ? "Убираю…" : "Встраиваю…";
  $("#deverr").textContent = "";
  try {
    await invoke(installed ? "uninstall_device" : "install_device", installed ? { id: b.dataset.id } : { id: b.dataset.id, composite: b.dataset.c === "true" });
  } catch (e) {
    $("#deverr").textContent = e === "cancelled" ? "Отменено." : "Не получилось: " + e;
  }
  loadDevices();
}
