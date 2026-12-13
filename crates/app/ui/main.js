const enabled = $("#enabled");
const mics = new MicList($("#mics"), true);
$("#nomics .mic-ico").innerHTML = ICON.mic;
let red = null;

function go(page) {
  document.querySelectorAll("nav button").forEach(x => x.classList.toggle("on", x.dataset.p === page));
  document.querySelectorAll(".page").forEach(p => {
    const on = p.id === page;
    p.classList.toggle("on", on);
    p.classList.toggle("rise", on);
  });
  if (page === "devices") loadDevices();
}
document.querySelectorAll("nav button").forEach(b => b.addEventListener("click", () => go(b.dataset.p)));
document.querySelectorAll("[data-goto]").forEach(b => b.addEventListener("click", () => go(b.dataset.goto)));
listen("goto", e => go(e.payload));

function render(st) {
  $("#ver").textContent = "v" + st.version;
  $("#ver2").textContent = "v" + st.version;
  document.body.classList.toggle("master-on", st.enabled);
  $("#hero").classList.toggle("on-state", st.enabled);
  enabled.checked = st.enabled;
  setPill($("#pill"), st);
  $("#sub").textContent = heroText(st, false);
  mics.update(st);
  $("#nomics").style.display = st.mics.length ? "none" : "";
  document.querySelectorAll("#model button").forEach(b => b.classList.toggle("on", b.dataset.m === st.model));
  $("#mhint").textContent = (MODEL[st.model]?.hint || "") + " · одна модель на все микрофоны";
  $("#autostart").checked = st.autostart;
  $("#lat").textContent = st.enabled ? Math.round(st.latency_ms) + " мс" : "0 мс";
  $("#cpu").textContent = st.enabled && st.cpu_pct > 0 ? (st.cpu_pct < 10 ? st.cpu_pct.toFixed(1) : Math.round(st.cpu_pct)) + "%" : "—";
  // the largest current reduction among the microphones being cleaned
  const cards = [...mics.cards.values()].filter(c => c.red != null);
  const best = cards.length ? Math.max(...cards.map(c => c.red)) : null;
  $("#red").textContent = best == null ? "—" : `−${best.toFixed(0)} дБ`;
}

(function frame() { mics.tick(); requestAnimationFrame(frame); })();
const refresh = poll(render, 100);

enabled.addEventListener("change", () => invoke("set_enabled", { enabled: enabled.checked }).then(refresh));
document.querySelectorAll("#model button").forEach(b =>
  b.addEventListener("click", () => invoke("set_model", { model: b.dataset.m }).then(refresh)));
$("#autostart").addEventListener("change", e => invoke("set_autostart", { on: e.target.checked }).catch(alert));
$("#log").addEventListener("click", () => invoke("open_log"));
$("#quit").addEventListener("click", () => invoke("quit"));
listen("settings-changed", refresh);

// devices

async function loadDevices() {
  const list = $("#devlist");
  try {
    const devs = await invoke("list_devices");
    list.innerHTML = devs.length ? devs.map(d => `
      <div class="card dev${d.installed ? " installed" : ""}" style="margin-bottom:8px">
        <div class="mic-ico">${d.composite || /array/i.test(d.name) ? ICON.laptop : ICON.mic}</div>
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
