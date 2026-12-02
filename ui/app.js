const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { getCurrentWindow } = window.__TAURI__.window;

const appWindow = getCurrentWindow();
let currentConfig = null;
let saveTimer = null;
let selectedHwnd = 0;
let logCount = 0;

// ---------------- Window Controls ----------------
document.getElementById("btn-min").addEventListener("click", () => appWindow.minimize());
document.getElementById("btn-close").addEventListener("click", () => appWindow.close());

// ---------------- Apple Segmented Nav ----------------
const navButtons = Array.from(document.querySelectorAll(".tab-btn"));
const indicator = document.getElementById("nav-indicator");

function moveIndicator(btn) {
  indicator.style.width = `${btn.offsetWidth}px`;
  indicator.style.transform = `translateX(${btn.offsetLeft - 3}px)`;
}

navButtons.forEach((btn) => {
  btn.addEventListener("click", () => {
    navButtons.forEach((b) => b.classList.remove("active"));
    btn.classList.add("active");
    moveIndicator(btn);

    const targetId = `page-${btn.dataset.page}`;
    document.querySelectorAll(".page").forEach((p) => {
      p.classList.toggle("active", p.id === targetId);
    });
  });
});

// ---------------- Capture Mode Segmented ----------------
const segButtons = Array.from(document.querySelectorAll(".seg-btn"));
const segThumb = document.getElementById("seg-thumb");

function setModeSegmented(mode, triggerSave = false) {
  const activeBtn = segButtons.find((b) => b.dataset.mode === mode) || segButtons[0];
  segButtons.forEach((b) => b.classList.toggle("active", b === activeBtn));
  segThumb.style.width = `${activeBtn.offsetWidth}px`;
  segThumb.style.transform = `translateX(${activeBtn.offsetLeft - 2}px)`;
  if (triggerSave && currentConfig) {
    currentConfig.capture_mode = activeBtn.dataset.mode;
    scheduleSave();
  }
}

segButtons.forEach((btn) => {
  btn.addEventListener("click", () => setModeSegmented(btn.dataset.mode, true));
});
window.addEventListener("resize", () => {
  const activeTab = document.querySelector(".tab-btn.active");
  if (activeTab) moveIndicator(activeTab);
  if (currentConfig) setModeSegmented(currentConfig.capture_mode, false);
});

// ---------------- Helpers ----------------
function setStatus(text, level = "info") {
  document.getElementById("statusbar").textContent = text;
  const dot = document.getElementById("sb-dot");
  dot.className = "sb-dot" + (level !== "info" ? ` ${level}` : "");
}

function updateRangeFill(el) {
  const min = Number(el.min || 0);
  const max = Number(el.max || 100);
  const val = Number(el.value || 0);
  const pct = max > min ? ((val - min) / (max - min)) * 100 : 0;
  el.style.setProperty("--pct", `${Math.max(0, Math.min(100, pct))}%`);
}

function applyFocusPillState() {
  const enabled = document.getElementById("only_when_game_focused").checked;
  const btn = document.getElementById("btn-focus-pill");
  btn.classList.toggle("active-blue", enabled);
}

function updateRegionBadge(region) {
  const badge = document.getElementById("region-badge");
  const exe = (currentConfig?.target_process || "").trim();
  const hasRegion = region && region.width >= 20 && region.height >= 20;

  if (hasRegion && exe) {
    badge.textContent = `${exe} • ${region.width}×${region.height}`;
  } else if (hasRegion) {
    badge.textContent = `Vùng quét ${region.width}×${region.height}`;
  } else if (exe) {
    badge.textContent = exe;
  } else {
    badge.textContent = "Chưa chọn ứng dụng";
  }
}

// ---------------- Apple Popover App Picker ----------------
const appMenu = document.getElementById("app-menu");
const appMenuList = document.getElementById("app-menu-list");
const appPickerBtn = document.getElementById("btn-app-picker");
const appPickerLabel = document.getElementById("app-picker-label");
let appMenuCloseTimer = null;

function openAppMenu() {
  clearTimeout(appMenuCloseTimer);
  appMenu.hidden = false;
  void appMenu.offsetWidth;
  appPickerBtn.classList.add("open");
  appMenu.classList.add("is-open");
}

function closeAppMenu(immediate = false) {
  clearTimeout(appMenuCloseTimer);
  appPickerBtn.classList.remove("open");
  appMenu.classList.remove("is-open");
  if (immediate) {
    appMenu.hidden = true;
  } else {
    appMenuCloseTimer = setTimeout(() => {
      if (!appMenu.classList.contains("is-open")) {
        appMenu.hidden = true;
      }
    }, 180);
  }
}

async function renderAppMenu(autoMatchSaved = false) {
  let windows = [];
  try {
    windows = await invoke("list_game_windows");
  } catch {}

  appMenuList.innerHTML = "";

  const currentExe = (currentConfig?.target_process || "").trim();

  // First item: All windows (unpinned)
  const anyBtn = document.createElement("button");
  anyBtn.type = "button";
  anyBtn.className = `app-menu-item ${selectedHwnd === 0 && !currentExe ? "selected" : ""}`;
  anyBtn.innerHTML = `
    <span class="item-exe-badge">TẤT CẢ</span>
    <span class="item-title">Mọi cửa sổ (Không khóa riêng app nào)</span>
    <span class="item-check">${selectedHwnd === 0 && !currentExe ? "✓" : ""}</span>
  `;
  anyBtn.addEventListener("click", () => chooseTargetWindow(0, "", "Mọi cửa sổ"));
  appMenuList.appendChild(anyBtn);

  let matchedDisplay = "";

  for (const w of windows) {
    const isSelected =
      (selectedHwnd !== 0 && w.hwnd === selectedHwnd) ||
      (selectedHwnd === 0 && currentExe && w.exe_name && w.exe_name.toLowerCase() === currentExe.toLowerCase());

    if (isSelected && !matchedDisplay) {
      matchedDisplay = w.exe_name ? `${w.title} (${w.exe_name})` : w.title;
      if (autoMatchSaved) selectedHwnd = w.hwnd;
    }

    const row = document.createElement("button");
    row.type = "button";
    row.className = `app-menu-item ${isSelected ? "selected" : ""}`;

    const badge = document.createElement("span");
    badge.className = "item-exe-badge";
    badge.textContent = (w.exe_name || "APP").replace(/\.exe$/i, "").toUpperCase();

    const title = document.createElement("span");
    title.className = "item-title";
    title.textContent = w.title;

    const state = document.createElement("span");
    state.className = "item-state";
    state.textContent = w.minimized ? "Thu nhỏ" : `${w.rect.width}×${w.rect.height}`;

    const check = document.createElement("span");
    check.className = "item-check";
    check.textContent = isSelected ? "✓" : "";

    row.append(badge, title, state, check);
    row.addEventListener("click", () => {
      const display = w.exe_name ? `${w.title} (${w.exe_name})` : w.title;
      chooseTargetWindow(w.hwnd, w.exe_name || "", display);
    });
    appMenuList.appendChild(row);
  }

  if (matchedDisplay) {
    appPickerLabel.textContent = matchedDisplay;
  } else if (currentExe) {
    appPickerLabel.textContent = `${currentExe} (Chưa mở)`;
  } else {
    appPickerLabel.textContent = "Chọn cửa sổ game hoặc trình duyệt...";
  }
}

async function chooseTargetWindow(hwnd, exeName, displayTitle) {
  closeAppMenu();
  selectedHwnd = hwnd;
  appPickerLabel.textContent = displayTitle || "Chọn cửa sổ game hoặc trình duyệt...";
  try {
    const res = await invoke("select_target_app", { hwnd, exeName });
    currentConfig = await invoke("get_config");
    applyConfigFieldsToUi(currentConfig);
    if (res) {
      if (res.detected_live) {
        setStatus(`Đã chọn ${res.title} • Thấy sub: "${res.sample_text.slice(0, 44)}"`, "ok");
      } else {
        setStatus(`Đã gắn vùng sub tự động cho ${res.title}.`, "ok");
      }
    } else if (exeName || hwnd !== 0) {
      setStatus(`Đã chọn ${displayTitle}.`, "ok");
    } else {
      setStatus("Đã chuyển sang chế độ Mọi cửa sổ.", "info");
    }
    updateRegionBadge(currentConfig?.ocr_region);
  } catch (err) {
    setStatus(String(err), "warn");
  }
}

document.getElementById("btn-app-picker").addEventListener("click", async (e) => {
  e.stopPropagation();
  closeAppleSelectMenu(true);
  const willOpen = appMenu.hidden || !appMenu.classList.contains("is-open");
  if (willOpen) {
    await renderAppMenu(false);
    openAppMenu();
  } else {
    closeAppMenu();
  }
});

document.getElementById("btn-refresh-windows").addEventListener("click", async (e) => {
  e.stopPropagation();
  await renderAppMenu(false);
});

document.addEventListener("click", (e) => {
  if (!appMenu.hidden && !document.getElementById("app-popover-host").contains(e.target)) {
    closeAppMenu();
  }
});

// ---------------- Config Binding ----------------
const TEXT_FIELDS = [
  "source_lang",
  "target_lang",
  "ocr_engine",
  "stt_engine",
  "translator_engine",
  "tts_engine",
  "ai_model",
  "ai_api_key",
  "stt_api_key",
  "ai_base_url",
  "game_context",
  "glossary",
];

function scheduleSave() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(persistConfig, 140);
}

async function persistConfig() {
  if (!currentConfig) return;
  for (const id of TEXT_FIELDS) {
    const el = document.getElementById(id);
    if (el) currentConfig[id] = el.value;
  }
  const activeMode = document.querySelector(".seg-btn.active")?.dataset.mode;
  if (activeMode) currentConfig.capture_mode = activeMode;

  currentConfig.auto_subtitle_mode = document.getElementById("auto_subtitle_mode").checked;
  currentConfig.auto_lock_subtitle_band = document.getElementById("auto_lock_subtitle_band").checked;
  currentConfig.smart_subtitle_filter = document.getElementById("smart_subtitle_filter").checked;
  currentConfig.only_when_game_focused = document.getElementById("only_when_game_focused").checked;
  currentConfig.ocr_interval_ms = Number(document.getElementById("ocr_interval_ms").value) || 45;

  currentConfig.vad_energy_threshold = Number(document.getElementById("vad_energy_threshold").value) || 0.015;
  currentConfig.vad_silence_ms = Number(document.getElementById("vad_silence_ms").value) || 350;
  currentConfig.echo_gate_enabled = document.getElementById("echo_gate_enabled").checked;
  currentConfig.audio_device_name = document.getElementById("audio_device_name").value || "";

  currentConfig.dubbing_enabled = document.getElementById("dubbing_enabled").checked;
  currentConfig.tts_volume = Number(document.getElementById("tts_volume").value);
  currentConfig.tts_speed = Number(document.getElementById("tts_speed").value);
  currentConfig.interrupt_previous_tts = document.getElementById("interrupt_previous_tts").checked;

  currentConfig.overlay.enabled = document.getElementById("overlay_enabled").checked;
  currentConfig.overlay.show_original = document.getElementById("overlay_show_original").checked;
  currentConfig.overlay.font_size = Number(document.getElementById("overlay_font_size").value) || 18;
  const rawOp = Number(document.getElementById("overlay_bg_opacity").value);
  currentConfig.overlay.bg_opacity = Number.isFinite(rawOp) ? Math.max(0, Math.min(240, rawOp)) : 175;
  currentConfig.overlay.width = Number(document.getElementById("overlay_width").value) || 860;

  await invoke("save_config", { cfg: currentConfig });
  applyFocusPillState();
  updateRegionBadge(currentConfig.ocr_region);
}

async function refreshAudioDevices(selectedName) {
  const sel = document.getElementById("audio_device_name");
  const devices = await invoke("list_audio_devices");
  sel.innerHTML = "";
  const defOpt = document.createElement("option");
  defOpt.value = "";
  defOpt.textContent = "Mặc định hệ thống";
  sel.appendChild(defOpt);

  for (const d of devices) {
    const opt = document.createElement("option");
    opt.value = d.name;
    opt.textContent = d.is_default ? `${d.name} [Mặc định]` : d.name;
    sel.appendChild(opt);
  }
  sel.value = selectedName || "";
  syncCustomSelect(sel);
}

// ---------------- Apple Frosted Select Popovers ----------------
const customSelectMap = new Map();
let activeSelectPortal = null;
let activeSelectSource = null;

function closeAppleSelectMenu(immediate = false) {
  if (activeSelectSource) {
    const rec = customSelectMap.get(activeSelectSource);
    if (rec) rec.btn.classList.remove("open");
    activeSelectSource = null;
  }
  if (!activeSelectPortal) return;
  const closingPortal = activeSelectPortal;
  activeSelectPortal = null;
  if (immediate) {
    closingPortal.remove();
    return;
  }
  closingPortal.classList.remove("is-open");
  closingPortal.classList.add("is-closing");
  setTimeout(() => {
    closingPortal.remove();
  }, 150);
}

function syncCustomSelect(selectEl) {
  const rec = customSelectMap.get(selectEl);
  if (!rec) return;
  const opt = selectEl.options[selectEl.selectedIndex] || selectEl.options[0];
  rec.label.textContent = opt ? opt.textContent : "";
  rec.btn.title = rec.label.textContent;
}

function syncAllCustomSelects() {
  for (const sel of customSelectMap.keys()) {
    syncCustomSelect(sel);
  }
}

function openAppleSelectMenu(selectEl, triggerBtn) {
  if (!appMenu.hidden) closeAppMenu(true);
  if (activeSelectSource === selectEl) {
    closeAppleSelectMenu();
    return;
  }
  closeAppleSelectMenu(true);

  const rect = triggerBtn.getBoundingClientRect();
  const portal = document.createElement("div");
  portal.className = "apple-select-portal";

  const list = document.createElement("div");
  list.className = "apple-select-list";

  let selectedItemEl = null;
  Array.from(selectEl.options).forEach((opt) => {
    const item = document.createElement("button");
    item.type = "button";
    const isSel = opt.value === selectEl.value;
    item.className = `apple-select-item${isSel ? " selected" : ""}`;

    const span = document.createElement("span");
    span.className = "apple-select-item-text";
    span.textContent = opt.textContent;

    const check = document.createElement("span");
    check.className = "apple-select-check";
    check.textContent = isSel ? "✓" : "";

    item.append(span, check);
    item.addEventListener("click", (e) => {
      e.stopPropagation();
      if (selectEl.value !== opt.value) {
        selectEl.value = opt.value;
        selectEl.dispatchEvent(new Event("change", { bubbles: true }));
      }
      syncCustomSelect(selectEl);
      closeAppleSelectMenu();
    });
    if (isSel) selectedItemEl = item;
    list.appendChild(item);
  });

  portal.appendChild(list);
  document.body.appendChild(portal);

  const isLang = Boolean(selectEl.closest(".lang-capsule"));
  const menuW = Math.min(
    window.innerWidth - 20,
    Math.max(Math.round(rect.width), isLang ? 184 : 220)
  );
  const left = Math.max(10, Math.min(Math.round(rect.left), window.innerWidth - menuW - 10));
  portal.style.width = `${menuW}px`;
  portal.style.left = `${left}px`;

  const spaceBelow = window.innerHeight - rect.bottom - 12;
  const spaceAbove = rect.top - 12;
  if (spaceBelow >= 170 || spaceBelow >= spaceAbove) {
    portal.dataset.dir = "down";
    const maxH = Math.max(110, Math.min(252, Math.floor(spaceBelow - 12)));
    list.style.maxHeight = `${maxH}px`;
    portal.style.top = `${Math.round(rect.bottom + 6)}px`;
  } else {
    portal.dataset.dir = "up";
    const maxH = Math.max(110, Math.min(252, Math.floor(spaceAbove - 12)));
    list.style.maxHeight = `${maxH}px`;
    const menuH = portal.offsetHeight;
    portal.style.top = `${Math.max(10, Math.round(rect.top - menuH - 6))}px`;
  }

  triggerBtn.classList.add("open");
  activeSelectPortal = portal;
  activeSelectSource = selectEl;

  if (selectedItemEl) {
    selectedItemEl.scrollIntoView({ block: "nearest" });
  }

  void portal.offsetWidth;
  portal.classList.add("is-open");
}

function upgradeAppleSelects() {
  document.querySelectorAll("select").forEach((sel) => {
    if (customSelectMap.has(sel)) return;
    sel.classList.add("native-select-upgraded");

    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "apple-select-btn";
    if (sel.classList.contains("ios-select")) {
      btn.classList.add("ios-select");
    }

    const label = document.createElement("span");
    label.className = "apple-select-label";

    const chevron = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    chevron.setAttribute("class", "apple-select-chevron");
    chevron.setAttribute("viewBox", "0 0 10 10");
    chevron.setAttribute("fill", "none");
    chevron.innerHTML =
      '<path d="M2 3.5L5 6.5L8 3.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>';

    btn.append(label, chevron);
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      openAppleSelectMenu(sel, btn);
    });

    sel.parentNode.insertBefore(btn, sel.nextSibling);
    customSelectMap.set(sel, { btn, label });
    syncCustomSelect(sel);
  });
}

document.addEventListener("click", (e) => {
  if (activeSelectPortal && !activeSelectPortal.contains(e.target)) {
    closeAppleSelectMenu();
  }
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeAppleSelectMenu();
});
window.addEventListener("blur", closeAppleSelectMenu);
document.querySelectorAll(".page").forEach((p) => {
  p.addEventListener("scroll", closeAppleSelectMenu, { passive: true });
});

function applyRunStatus(running) {
  const pill = document.getElementById("status-pill");
  const txt = document.getElementById("status-text");
  const btn = document.getElementById("btn-run");
  const lbl = document.getElementById("btn-run-label");
  const icon = document.getElementById("run-icon");
  pill.classList.remove("paused");
  pill.classList.toggle("running", running);
  btn.classList.toggle("running", running);
  txt.textContent = running ? "Đang dịch" : "Sẵn sàng";
  lbl.textContent = running ? "Dừng" : "Bắt đầu";
  icon.innerHTML = running
    ? '<rect x="6" y="6" width="12" height="12" rx="2"/>'
    : '<polygon points="6 4 20 12 6 20 6 4"/>';
  setStatus(running ? "Đang quét phụ đề trực tiếp..." : "Đã dừng.", running ? "ok" : "info");
}

function applyMuteStatus(muted) {
  const btn = document.getElementById("btn-mute");
  document.getElementById("mute-label").textContent = muted ? "Tắt tiếng" : "Tiếng";
  btn.classList.toggle("active-blue", !muted);
  btn.classList.toggle("muted", muted);
}

function applyLockStatus(locked) {
  if (currentConfig?.overlay) {
    currentConfig.overlay.locked = locked;
  }
  const btn = document.getElementById("btn-lock");
  document.getElementById("lock-label").textContent = locked ? "Đã khóa" : "Overlay";
  btn.classList.toggle("active-blue", locked);
}

function applyConfigFieldsToUi(cfg) {
  if (!cfg) return;
  for (const id of TEXT_FIELDS) {
    const el = document.getElementById(id);
    if (el && cfg[id] !== undefined) el.value = cfg[id];
  }
  setModeSegmented(cfg.capture_mode, false);

  document.getElementById("auto_subtitle_mode").checked = cfg.auto_subtitle_mode ?? true;
  document.getElementById("auto_lock_subtitle_band").checked = cfg.auto_lock_subtitle_band ?? true;
  document.getElementById("smart_subtitle_filter").checked = cfg.smart_subtitle_filter ?? true;
  document.getElementById("only_when_game_focused").checked = cfg.only_when_game_focused ?? true;
  document.getElementById("ocr_interval_ms").value = cfg.ocr_interval_ms;

  document.getElementById("vad_energy_threshold").value = cfg.vad_energy_threshold;
  document.getElementById("vad_silence_ms").value = cfg.vad_silence_ms;
  document.getElementById("echo_gate_enabled").checked = cfg.echo_gate_enabled;

  document.getElementById("dubbing_enabled").checked = cfg.dubbing_enabled;
  const volEl = document.getElementById("tts_volume");
  volEl.value = cfg.tts_volume;
  document.getElementById("vol-val").textContent = cfg.tts_volume;
  updateRangeFill(volEl);

  const spdEl = document.getElementById("tts_speed");
  spdEl.value = cfg.tts_speed;
  document.getElementById("speed-val").textContent = Number(cfg.tts_speed).toFixed(2);
  updateRangeFill(spdEl);

  document.getElementById("interrupt_previous_tts").checked = cfg.interrupt_previous_tts;

  if (cfg.overlay) {
    document.getElementById("overlay_enabled").checked = cfg.overlay.enabled;
    document.getElementById("overlay_show_original").checked = cfg.overlay.show_original;
    document.getElementById("overlay_font_size").value = cfg.overlay.font_size;
    document.getElementById("overlay_bg_opacity").value = cfg.overlay.bg_opacity;
    document.getElementById("overlay_width").value = cfg.overlay.width;
  }
  syncAllCustomSelects();
}

async function init() {
  moveIndicator(document.querySelector(".tab-btn.active"));
  upgradeAppleSelects();

  currentConfig = await invoke("get_config");
  applyConfigFieldsToUi(currentConfig);

  await renderAppMenu(true);
  await refreshAudioDevices(currentConfig.audio_device_name);
  applyFocusPillState();
  updateRegionBadge(currentConfig.ocr_region);

  const [running, muted, locked] = await invoke("get_status");
  applyRunStatus(running);
  applyMuteStatus(muted);
  applyLockStatus(locked);

  document.querySelectorAll("input, select, textarea").forEach((el) => {
    el.addEventListener("input", () => {
      if (el.id === "tts_volume") {
        document.getElementById("vol-val").textContent = el.value;
        updateRangeFill(el);
      }
      if (el.id === "tts_speed") {
        document.getElementById("speed-val").textContent = Number(el.value).toFixed(2);
        updateRangeFill(el);
      }
      scheduleSave();
    });
    el.addEventListener("change", scheduleSave);
  });

  invoke("check_latest_release")
    .then((tag) => {
      if (tag) {
        const chip = document.getElementById("update-chip");
        chip.textContent = `Bản mới ${tag}`;
        chip.style.display = "inline-flex";
      }
    })
    .catch(() => {});
}

// ---------------- Action Buttons ----------------
document.getElementById("update-chip").addEventListener("click", () => {
  invoke("open_releases_page");
});

document.getElementById("btn-focus-pill").addEventListener("click", async () => {
  const cb = document.getElementById("only_when_game_focused");
  cb.checked = !cb.checked;
  applyFocusPillState();
  await persistConfig();
  setStatus(cb.checked ? "Đã bật khóa theo app đang chọn." : "Đã tắt khóa focus: đọc mọi lúc.", "info");
});

document.getElementById("btn-swap-lang").addEventListener("click", async () => {
  const src = document.getElementById("source_lang");
  const dst = document.getElementById("target_lang");
  if (src.value === "auto") return;
  const oldSrc = src.value;
  if (Array.from(src.options).some((o) => o.value === dst.value) &&
      Array.from(dst.options).some((o) => o.value === oldSrc)) {
    src.value = dst.value;
    dst.value = oldSrc;
    syncCustomSelect(src);
    syncCustomSelect(dst);
    await persistConfig();
    setStatus("Đã đổi chiều ngôn ngữ.", "ok");
  }
});

document.getElementById("btn-auto-region").addEventListener("click", async () => {
  await persistConfig();
  setStatus("Đang tự nhận diện dải phụ đề cho app đã chọn...", "info");
  try {
    const info = await invoke("auto_detect_subtitle_region");
    selectedHwnd = info.hwnd || selectedHwnd;
    if (info.detected_live) {
      setStatus(`Thấy sub ở ${info.title}: "${info.sample_text.slice(0, 44)}"`, "ok");
    } else {
      setStatus(`Đã gắn vùng phụ đề tự động cho ${info.title}.`, "ok");
    }
    await renderAppMenu(false);
  } catch (err) {
    setStatus(String(err), "warn");
  }
});

document.getElementById("btn-run").addEventListener("click", async () => {
  await persistConfig();
  const needsScreen = currentConfig.capture_mode === "screen_ocr" || currentConfig.capture_mode === "both";
  const hasRegion = currentConfig.ocr_region?.width >= 20 && currentConfig.ocr_region?.height >= 20;
  if (needsScreen && !hasRegion && !currentConfig.auto_subtitle_mode) {
    setStatus("Khoanh vùng phụ đề để tự động bắt đầu...", "warn");
    await invoke("open_region_selector");
    return;
  }
  await invoke("toggle_running");
});

async function handleResetSubTracker() {
  await invoke("reset_subtitle_tracker");
  setStatus("Đã mở khóa vùng sub: AI sẽ quét lại toàn màn hình từ đầu.", "ok");
}

document.getElementById("btn-reset-sub").addEventListener("click", handleResetSubTracker);
document.getElementById("btn-reset-sub-settings").addEventListener("click", handleResetSubTracker);

document.getElementById("btn-reset-all").addEventListener("click", async () => {
  currentConfig = await invoke("reset_all_settings");
  selectedHwnd = 0;
  appPickerLabel.textContent = "Chọn cửa sổ game hoặc trình duyệt...";
  applyConfigFieldsToUi(currentConfig);
  applyFocusPillState();
  updateRegionBadge(currentConfig?.ocr_region);
  await renderAppMenu(false);
  setStatus("Đã đưa toàn bộ cài đặt về mặc định như mới.", "ok");
});

document.getElementById("btn-mute").addEventListener("click", () => invoke("toggle_mute"));
document.getElementById("btn-region").addEventListener("click", () => invoke("open_region_selector"));
document.getElementById("btn-lock").addEventListener("click", () => invoke("toggle_overlay_lock"));
document.getElementById("btn-test").addEventListener("click", async () => {
  await persistConfig();
  try {
    await invoke("test_voice_and_overlay");
    setStatus("Đang phát thử giọng đọc & Overlay.", "ok");
  } catch (err) {
    setStatus(String(err), "err");
  }
});
document.getElementById("btn-preview-ov").addEventListener("click", async () => {
  await persistConfig();
  await invoke("preview_overlay");
});
document.getElementById("btn-reset-ov").addEventListener("click", async () => {
  await invoke("reset_overlay_position");
  setStatus("Đã đưa Overlay về giữa dưới màn hình.", "ok");
});
document.getElementById("btn-refresh-audio").addEventListener("click", () => {
  refreshAudioDevices(currentConfig?.audio_device_name || "");
});

document.querySelectorAll(".eye-btn").forEach((btn) => {
  btn.addEventListener("click", () => {
    const target = document.getElementById(btn.dataset.eye);
    if (!target) return;
    const isPw = target.type === "password";
    target.type = isPw ? "text" : "password";
    btn.textContent = isPw ? "Ẩn" : "Hiện";
  });
});

document.getElementById("btn-copy-hero").addEventListener("click", async () => {
  const txt = document.getElementById("hero-trans").textContent.trim();
  if (!txt) return;
  try {
    await navigator.clipboard.writeText(txt);
    setStatus("Đã sao chép bản dịch.", "ok");
  } catch {}
});

document.getElementById("btn-clear-log").addEventListener("click", () => {
  logCount = 0;
  document.getElementById("log-count").textContent = "0";
  const feed = document.getElementById("history-feed");
  feed.innerHTML = '<div class="history-empty" id="history-empty">Chờ câu thoại đầu tiên...</div>';
  document.getElementById("hero-orig").textContent = "";
  document.getElementById("hero-trans").textContent = "Chọn ứng dụng ở phía trên rồi nhấn Bắt đầu (F8)";
  document.getElementById("hero-meta").textContent = "";
  document.getElementById("hero-source-pill").style.display = "none";
});

// ---------------- Backend Events ----------------
listen("pipeline-status", (ev) => applyRunStatus(Boolean(ev.payload)));
listen("mute-status", (ev) => applyMuteStatus(Boolean(ev.payload)));
listen("overlay-lock-status", (ev) => applyLockStatus(Boolean(ev.payload)));

listen("focus-paused", (ev) => {
  const paused = Boolean(ev.payload);
  const pill = document.getElementById("status-pill");
  const txt = document.getElementById("status-text");
  if (paused) {
    pill.classList.add("paused");
    txt.textContent = "Chờ mở app";
    setStatus(`Đang tạm dừng vì chưa ở trong ${currentConfig?.target_process || "cửa sổ đã chọn"}.`, "warn");
  } else {
    pill.classList.remove("paused");
    txt.textContent = "Đang dịch";
    setStatus("Đang quét phụ đề trực tiếp...", "ok");
  }
});

listen("region-updated", (ev) => {
  if (currentConfig) currentConfig.ocr_region = ev.payload;
  updateRegionBadge(ev.payload);
});

listen("target-process-updated", async (ev) => {
  const exe = String(ev.payload || "").trim();
  if (currentConfig) currentConfig.target_process = exe;
  await renderAppMenu(false);
  updateRegionBadge(currentConfig?.ocr_region);
});

listen("audio-level", (ev) => {
  const pct = Math.max(0, Math.min(100, Math.round(Number(ev.payload) * 800)));
  document.getElementById("audio-meter").style.width = `${pct}%`;
});

listen("pipeline-error", (ev) => {
  setStatus(String(ev.payload), "err");
});

listen("subtitle", (ev) => {
  const s = ev.payload;
  const now = new Date().toLocaleTimeString("vi-VN", { hour12: false });
  const srcPill = document.getElementById("hero-source-pill");
  srcPill.textContent = s.source_tag || "OCR";
  srcPill.style.display = "inline-flex";

  const breakdown = s.ocr_ms || s.trans_ms ? ` (OCR ${s.ocr_ms || 0} + Dịch ${s.trans_ms || 0})` : "";
  document.getElementById("hero-meta").textContent = `${s.latency_ms} ms${breakdown} • ${now}`;
  document.getElementById("hero-orig").textContent = s.original_text;
  document.getElementById("hero-trans").textContent = s.translated_text;

  const empty = document.getElementById("history-empty");
  if (empty) empty.remove();

  logCount += 1;
  document.getElementById("log-count").textContent = String(logCount);

  const feed = document.getElementById("history-feed");
  const item = document.createElement("div");
  item.className = "history-item";
  item.title = "Bấm để sao chép";

  const meta = document.createElement("div");
  meta.className = "history-meta";
  const tagSpan = document.createElement("span");
  tagSpan.className = "history-tag";
  tagSpan.textContent = `${s.source_tag} • ${s.latency_ms}ms`;
  const timeSpan = document.createElement("span");
  timeSpan.textContent = now;
  meta.append(tagSpan, timeSpan);

  const origDiv = document.createElement("div");
  origDiv.className = "history-orig";
  origDiv.textContent = s.original_text;

  const transDiv = document.createElement("div");
  transDiv.className = "history-trans";
  transDiv.textContent = s.translated_text;

  item.append(meta, origDiv, transDiv);
  item.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(s.translated_text);
      setStatus("Đã sao chép dòng thoại.", "ok");
    } catch {}
  });

  feed.appendChild(item);
  while (feed.children.length > 12) {
    feed.firstElementChild.remove();
  }
  feed.scrollTop = feed.scrollHeight;
});

init();
