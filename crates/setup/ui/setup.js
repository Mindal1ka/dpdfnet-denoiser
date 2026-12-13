const T = window.__TAURI__;
const invoke = (c, a) => T.core.invoke(c, a);
const $ = s => document.querySelector(s);
const win = T.window.getCurrentWindow();
navigator.userAgentData?.getHighEntropyValues(["platformVersion"]).then(v => {
  if (parseInt(v.platformVersion) < 13) document.documentElement.classList.add("legacy");
});
const esc = s => String(s).replace(/[&<>"]/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
const ICON = {
  mic: `<svg width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><rect x="7" y="2.5" width="6" height="10" rx="3"/><path d="M4.5 9.5a5.5 5.5 0 0 0 11 0M10 15v2.5"/></svg>`,
  laptop: `<svg width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="4" width="12" height="8.5" rx="1.4"/><path d="M2.5 15.5h15"/></svg>`,
  check: `<svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="2"><path d="M2.5 6.2 5 8.5l4.5-5"/></svg>`,
};
const mb = n => n >= 1e9 ? (n / 1e9).toFixed(n >= 1e10 ? 0 : 1) + " ГБ" : Math.round(n / 1e6) + " МБ";

// ---- the waveform in the side panel: noise on the left turning into a clean line ----
(function wave() {
  let n = "M0 35", c = "";
  let seed = 7; const rnd = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);
  for (let x = 0; x <= 140; x += 3) n += ` L${x} ${(35 + (rnd() - .5) * 46 * (1 - x / 190)).toFixed(1)}`;
  for (let x = 120; x <= 272; x += 2) {
    const a = Math.min(1, (x - 120) / 40) * 14;
    c += (x === 120 ? "M" : " L") + `${x} ${(35 + Math.sin(x / 9) * a * Math.sin(x / 31 + 1)).toFixed(1)}`;
  }
  $("#noisy").setAttribute("d", n); $("#clean").setAttribute("d", c); $("#glint").setAttribute("d", c);
})();

let info, mode, cur = null, order = [];
const STEPS = {
  install: [["p-path", "Папка"], ["p-opts", "Параметры"], ["p-run", "Установка"], ["p-done", "Готово"]],
  uninstall: [["p-confirm", "Подтверждение"], ["p-run", "Удаление"], ["p-done", "Готово"]],
};

function go(id) {
  const steps = STEPS[mode];
  const iNew = steps.findIndex(s => s[0] === id), iOld = steps.findIndex(s => s[0] === cur);
  document.querySelectorAll(".page").forEach(p => p.classList.remove("on", "back"));
  const p = $("#" + id);
  if (iNew >= 0 && iOld > iNew) p.classList.add("back");
  void p.offsetWidth; p.classList.add("on");
  cur = id;
  const at = iNew >= 0 ? iNew : Math.max(iOld, 0);
  $("#steps").innerHTML = steps.map(([, name], i) =>
    `<li class="${i < at ? "done" : i === at ? "now" : ""}"><i>${i < at ? ICON.check : i + 1}</i>${name}</li>`).join("");
  const busy = id === "p-run";
  $("#x").disabled = busy;
}

// ---- folder page ----
let checkTimer;
async function checkPath() {
  const v = $("#path").value;
  const r = await invoke("check_path", { path: v });
  const hint = $("#hint");
  const enough = !r.free || r.free > info.need_bytes;
  hint.className = "hint" + (r.ok && enough ? "" : " bad");
  hint.textContent = !r.ok ? r.message
    : !enough ? `На диске не хватает места: нужно ${mb(info.need_bytes)}, свободно ${mb(r.free)}`
    : `Нужно ${mb(info.need_bytes)}` + (r.free ? ` · свободно ${mb(r.free)}` : "");
  $("#to-opts").disabled = !(r.ok && enough);
  return r.ok && enough;
}
$("#path").addEventListener("input", () => { clearTimeout(checkTimer); checkTimer = setTimeout(checkPath, 200); });
$("#browse").addEventListener("click", async () => {
  const p = await invoke("pick_folder", { current: $("#path").value });
  if (p) { $("#path").value = p; checkPath(); }
});
$("#to-opts").addEventListener("click", async () => { if (await checkPath()) go("p-opts"); });
$("#back-path").addEventListener("click", () => go("p-path"));

// ---- options page ----
function renderMics() {
  const list = $("#mics");
  if (!info.mics.length) { list.innerHTML = `<div class="card faint" style="font-size:13px">Активных микрофонов не нашлось. Встроить шумодав можно будет позже в приложении.</div>`; return; }
  list.innerHTML = info.mics.map((m, i) => `
    <div class="card mic ${m.want ? "sel" : ""}" data-i="${i}">
      <div class="ic">${m.composite || /array/i.test(m.kind) ? ICON.laptop : ICON.mic}</div>
      <div class="grow">
        <div><b>${esc(m.name)}</b>${m.default ? '<span class="badge">по умолчанию</span>' : ""}${m.installed ? '<span class="badge ok">уже встроен</span>' : ""}</div>
        <div class="sub">${esc(m.kind)}${m.composite ? " · драйвер со своими эффектами, экспериментально" : ""}${m.installed && !m.want ? " · будет убран" : ""}</div>
      </div>
      <div class="check">${ICON.check}</div>
    </div>`).join("");
  list.querySelectorAll(".mic").forEach(el => el.addEventListener("click", () => {
    const m = info.mics[+el.dataset.i]; m.want = !m.want; renderMics();
  }));
}

$("#install").addEventListener("click", () => run("install"));
$("#uninstall").addEventListener("click", () => run("uninstall"));
$("#rmdata").addEventListener("click", e => e.currentTarget.classList.toggle("sel"));
$("#launch").addEventListener("click", e => e.currentTarget.classList.toggle("sel"));

// ---- running ----
let lastAction, lastWarn = null, compatTried = false;
async function run(action) {
  lastAction = action;
  $("#run-title").textContent = action === "install" ? (info.existing ? "Обновляю" : "Устанавливаю") : "Удаляю";
  $("#pct").textContent = "0"; $("#bar").style.width = "0"; $("#step").textContent = "…";
  go("p-run");
  if (action === "install") {
    await invoke("start_install", { opts: {
      path: $("#path").value, autostart: $("#autostart").checked, desktop: $("#desktop").checked,
      mics: info.mics.map(m => ({ id: m.id, composite: m.composite, want: !!m.want, installed: m.installed })),
    } });
  } else {
    await invoke("start_uninstall", { removeData: $("#rmdata").classList.contains("sel") });
  }
  const t = setInterval(async () => {
    const p = await invoke("progress");
    $("#pct").textContent = p.pct; $("#bar").style.width = p.pct + "%"; $("#step").textContent = p.text;
    if (!p.done) return;
    clearInterval(t);
    if (p.error) { $("#err").textContent = p.error; go("p-err"); return; }
    lastWarn = p.warn;
    setTimeout(() => showDone(action), 350);
  }, 120);
}

function showDone(action) {
  if (action === "install") {
    const on = info.mics.filter(m => m.want).map(m => m.name);
    $("#done-title").textContent = info.existing ? "Обновлено" : "Готово";
    $("#done-text").textContent = (on.length ? `Шумодав встроен в ${on.join(" и ")}. ` : "Встроить шумодав в микрофон можно в приложении, раздел «Микрофоны». ")
      + "Иконка приложения появится в трее рядом с часами.";
    $("#launch").style.display = "";
    const wb = $("#warnbox");
    wb.style.display = lastWarn === "not-loaded" ? "" : "none";
    if (lastWarn === "not-loaded") {
      $("#done-title").textContent = "Установлено, но есть нюанс";
      if (compatTried) {
        $("#warn-text").textContent = "Не помогло: Windows всё равно не загружает шумодав. Посмотрите журнал (в приложении: Настройки → Журнал драйвера) и напишите нам на GitHub.";
        $("#compat").style.display = "none";
      }
    }
  } else {
    $("#done-title").textContent = "Удалено";
    $("#done-text").textContent = "Микрофоны работают как раньше. Спасибо, что попробовали DPDFNet Denoiser.";
    $("#launch").style.display = "none";
  }
  go("p-done");
}
$("#finish").addEventListener("click", () => invoke("finish", { launch: lastAction === "install" && $("#launch").classList.contains("sel") }));
$("#compat").addEventListener("click", async () => {
  compatTried = true;
  $("#run-title").textContent = "Включаю совместимость";
  $("#pct").textContent = "0"; $("#bar").style.width = "0"; $("#step").textContent = "…";
  go("p-run");
  await invoke("start_compat", { mics: info.mics.map(m => ({ id: m.id, composite: m.composite, want: !!m.want, installed: m.installed })) });
  const t = setInterval(async () => {
    const p = await invoke("progress");
    $("#pct").textContent = p.pct; $("#bar").style.width = p.pct + "%"; $("#step").textContent = p.text;
    if (!p.done) return;
    clearInterval(t);
    lastWarn = p.error ? "not-loaded" : p.warn;
    showDone("install");
  }, 120);
});
$("#retry").addEventListener("click", () => go(lastAction === "install" ? "p-opts" : "p-confirm"));

// ---- window chrome ----
$("#min").addEventListener("click", () => win.minimize());
$("#x").addEventListener("click", () => invoke("finish", { launch: false }));
document.querySelectorAll("[data-close]").forEach(b => b.addEventListener("click", () => invoke("finish", { launch: false })));
document.addEventListener("keydown", e => { if (e.key === "Escape" && cur !== "p-run") invoke("finish", { launch: false }); });

// ---- start ----
(async () => {
  info = await invoke("info");
  mode = info.mode;
  $("#ver").textContent = "v" + info.version;
  document.title = mode === "install" ? "Установка DPDFNet Denoiser" : "Удаление DPDFNet Denoiser";
  if (mode === "uninstall") { go("p-confirm"); return; }
  const anyInstalled = info.mics.some(m => m.installed);
  info.mics.forEach(m => m.want = m.installed || (!anyInstalled && m.default));
  $("#path").value = info.default_path;
  if (info.existing) $("#autostart").checked = info.autostart;
  if (info.existing) {
    $("#existing").style.display = "";
    $("#ex-title").textContent = `Уже установлен v${info.existing.version}`;
    $("#path").disabled = true; $("#browse").disabled = true;
    $("#install-label").textContent = "Обновить";
  }
  renderMics();
  go("p-path");
  if (!info.payload_ok) {
    $("#err").textContent = "Этот установщик собран без файлов программы. Соберите его через tools/build-installer.ps1.";
    $("#retry").style.display = "none";
    go("p-err");
  } else checkPath();
})();
