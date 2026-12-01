const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { getCurrentWindow } = window.__TAURI__.window;

const appWindow = getCurrentWindow();
let currentConfig = null;
let saveTimer = null;

// ---------------- Spring Click Ripple ----------------
document.addEventListener("pointerdown", (e) => {
  const btn = e.target.closest(".spring-btn");
  if (!btn) return;
  const rect = btn.getBoundingClientRect();
  const size = Math.max(rect.width, rect.height);
  const wave = document.createElement("span");
  wave.className = "ripple-wave";
  wave.style.width = `${size}px`;
  wave.style.height = `${size}px`;
  wave.style.left = `${e.clientX - rect.left - size / 2}px`;
  wave.style.top = `${e.clientY - rect.top - size / 2}px`;
  btn.appendChild(wave);
  wave.addEventListener("animationend", () => wave.remove(), { once: true });
});

// ---------------- Titlebar Controls ----------------
document.getElementById("btn-min").addEventListener("click", () => appWindow.minimize());
document.getElementById("btn-close").addEventListener("click", () => appWindow.close());

// ---------------- Top Floating Pill Tabs ----------------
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

// ---------------- Segmented Control (Capture Mode) ----------------
const segButtons = Array.from(document.querySelectorAll(".seg-btn"));
const segThumb = document.getElementById("seg-thumb");

function setModeSegmented(mode, triggerSave = false) {
  let activeBtn = segButtons.find((b) => b.dataset.mode === mode) || segButtons[0];
  segButtons.forEach((b) => b.classList.toggle("active", b === activeBtn));
  segThumb.style.width = `${activeBtn.offsetWidth}px`;
  segThumb.style.transform = `translateX(${activeBtn.offsetLeft - 3}px)`;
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

// ---------------- Config Binding ----------------
const TEXT_FIELDS = [
  "source_lang",
  "target_lang",
  "ocr_engine",
  "stt_engine",
  "translator_engine",
  "tts_engine",
  "tts_tone_preset",
  "ai_model",
  "ai_api_key",
  "stt_api_key",
  "ai_base_url",
  "game_context",
  "glossary",
];

function formatPitchLabel(val) {
  const n = Number(val) || 0;
  const sign = n > 0 ? "+" : "";
  if (n <= -1.5) return `${n.toFixed(1)} st (Trầm / Nam)`;
  if (n >= 1.5) return `+${n.toFixed(1)} st (Thanh / Nữ)`;
  return `${sign}${n.toFixed(1)} st (Chuẩn)`;
}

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

  currentConfig.ocr_interval_ms = Number(document.getElementById("ocr_interval_ms").value) || 400;
  currentConfig.target_process = document.getElementById("target_process").value || "";
  currentConfig.only_when_game_focused = document.getElementById("only_when_game_focused").checked;
  currentConfig.subtitle_contrast_boost = document.getElementById("subtitle_contrast_boost").checked;
  currentConfig.vad_energy_threshold = Number(document.getElementById("vad_energy_threshold").value) || 0.015;
  currentConfig.vad_silence_ms = Number(document.getElementById("vad_silence_ms").value) || 450;
  currentConfig.echo_gate_enabled = document.getElementById("echo_gate_enabled").checked;
  currentConfig.audio_device_name = document.getElementById("audio_device_name").value || "";

  currentConfig.dubbing_enabled = document.getElementById("dubbing_enabled").checked;
  currentConfig.tts_voice = document.getElementById("tts_voice").value || "";
  currentConfig.tts_pitch_semitones = Number(document.getElementById("tts_pitch_semitones").value) || 0;
  currentConfig.tts_auto_emotion = document.getElementById("tts_auto_emotion").checked;
  currentConfig.tts_volume = Number(document.getElementById("tts_volume").value);
  currentConfig.tts_speed = Number(document.getElementById("tts_speed").value);
  currentConfig.interrupt_previous_tts = document.getElementById("interrupt_previous_tts").checked;

  currentConfig.overlay.enabled = document.getElementById("overlay_enabled").checked;
  currentConfig.overlay.show_original = document.getElementById("overlay_show_original").checked;
  currentConfig.overlay.font_size = Number(document.getElementById("overlay_font_size").value) || 18;
  currentConfig.overlay.bg_opacity = Number(document.getElementById("overlay_bg_opacity").value) || 175;
  currentConfig.overlay.width = Number(document.getElementById("overlay_width").value) || 860;

  await invoke("save_config", { cfg: currentConfig });
  updateRegionBadge(currentConfig.ocr_region);
}

function updateRegionBadge(region) {
  const badge = document.getElementById("region-badge");
  const target = (currentConfig?.target_process || "").trim();
  if (region && region.width >= 20 && region.height >= 20) {
    badge.textContent = target
      ? `OCR: ${region.width}×${region.height} • ${target}`
      : `OCR: ${region.width}×${region.height}`;
    badge.className = "region-chip ok";
  } else {
    badge.textContent = "Chưa chọn vùng (F10)";
    badge.className = "region-chip warn";
  }
}

async function refreshGameWindows(selectedExe) {
  const sel = document.getElementById("target_process");
  let windows = [];
  try {
    windows = await invoke("list_game_windows");
  } catch (_) {}

  sel.innerHTML = "";
  const anyOpt = document.createElement("option");
  anyOpt.value = "";
  anyOpt.textContent = "Mọi cửa sổ (Không khóa theo app)";
  sel.appendChild(anyOpt);

  const seen = new Set();
  for (const w of windows) {
    const key = (w.exe_name || "").toLowerCase();
    if (!key || seen.has(key)) continue;
    seen.add(key);
    const opt = document.createElement("option");
    opt.value = w.exe_name;
    const shortTitle = (w.title || "").slice(0, 34);
    opt.textContent = shortTitle ? `${w.exe_name} — ${shortTitle}` : w.exe_name;
    sel.appendChild(opt);
  }

  const wanted = (selectedExe || "").trim();
  if (wanted && !seen.has(wanted.toLowerCase())) {
    const savedOpt = document.createElement("option");
    savedOpt.value = wanted;
    savedOpt.textContent = `${wanted} (Đã lưu)`;
    sel.appendChild(savedOpt);
  }
  sel.value = wanted;
}

async function refreshAudioDevices(selectedName) {
  const sel = document.getElementById("audio_device_name");
  const devices = await invoke("list_audio_devices");
  sel.innerHTML = "";
  const defOpt = document.createElement("option");
  defOpt.value = "";
  defOpt.textContent = "Mặc định hệ thống (Speakers Loopback)";
  sel.appendChild(defOpt);

  for (const d of devices) {
    const opt = document.createElement("option");
    opt.value = d.name;
    opt.textContent = d.is_default ? `${d.name} [Mặc định]` : d.name;
    sel.appendChild(opt);
  }
  sel.value = selectedName || "";
}

function applyRunStatus(running) {
  const pill = document.getElementById("status-pill");
  const txt = document.getElementById("status-text");
  const btn = document.getElementById("btn-run");
  const lbl = document.getElementById("btn-run-label");
  const icon = document.getElementById("run-icon");
  pill.classList.toggle("running", running);
  btn.classList.toggle("running", running);
  txt.textContent = running ? "Đang dịch" : "Sẵn sàng";
  lbl.textContent = running ? "Dừng dịch" : "Bắt đầu dịch";
  icon.innerHTML = running
    ? '<rect x="6" y="6" width="12" height="12" rx="2"/>'
    : '<polygon points="6 4 20 12 6 20 6 4"/>';
  document.getElementById("statusbar").textContent = running
    ? `Đang chạy trực tiếp (${currentConfig?.capture_mode || "both"})...`
    : "Đã dừng.";
}

function applyMuteStatus(muted) {
  document.getElementById("mute-label").textContent = muted ? "Tiếng: Tắt" : "Tiếng: Bật";
}

function applyLockStatus(locked) {
  document.getElementById("lock-label").textContent = locked ? "Overlay: Khóa" : "Overlay: Mở";
}

async function refreshTtsVoices(selectedId) {
  const sel = document.getElementById("tts_voice");
  let voices = [];
  try {
    voices = await invoke("list_tts_voices");
  } catch (_) {}

  sel.innerHTML = "";
  const autoOpt = document.createElement("option");
  autoOpt.value = "";
  autoOpt.textContent = "Tự động chọn theo ngôn ngữ dịch";
  sel.appendChild(autoOpt);

  for (const v of voices) {
    const opt = document.createElement("option");
    opt.value = v.id;
    opt.textContent = `${v.display_name} (${v.language} • ${v.gender})`;
    sel.appendChild(opt);
  }
  const wanted = (selectedId || "").trim();
  if (wanted && !voices.some((v) => v.id === wanted)) {
    const savedOpt = document.createElement("option");
    savedOpt.value = wanted;
    savedOpt.textContent = `${wanted} (Đã lưu)`;
    sel.appendChild(savedOpt);
  }
  sel.value = wanted;
}

async function init() {
  moveIndicator(document.querySelector(".tab-btn.active"));

  currentConfig = await invoke("get_config");
  for (const id of TEXT_FIELDS) {
    const el = document.getElementById(id);
    if (el && currentConfig[id] !== undefined) el.value = currentConfig[id];
  }
  setModeSegmented(currentConfig.capture_mode, false);

  document.getElementById("ocr_interval_ms").value = currentConfig.ocr_interval_ms;
  document.getElementById("only_when_game_focused").checked = currentConfig.only_when_game_focused ?? true;
  document.getElementById("subtitle_contrast_boost").checked = currentConfig.subtitle_contrast_boost ?? true;
  document.getElementById("vad_energy_threshold").value = currentConfig.vad_energy_threshold;
  document.getElementById("vad_silence_ms").value = currentConfig.vad_silence_ms;
  document.getElementById("echo_gate_enabled").checked = currentConfig.echo_gate_enabled;

  document.getElementById("dubbing_enabled").checked = currentConfig.dubbing_enabled;
  document.getElementById("tts_pitch_semitones").value = currentConfig.tts_pitch_semitones ?? 0;
  document.getElementById("pitch-val").textContent = formatPitchLabel(currentConfig.tts_pitch_semitones ?? 0);
  document.getElementById("tts_auto_emotion").checked = currentConfig.tts_auto_emotion ?? true;
  document.getElementById("tts_volume").value = currentConfig.tts_volume;
  document.getElementById("vol-val").textContent = currentConfig.tts_volume;
  document.getElementById("tts_speed").value = currentConfig.tts_speed;
  document.getElementById("speed-val").textContent = Number(currentConfig.tts_speed).toFixed(2);
  document.getElementById("interrupt_previous_tts").checked = currentConfig.interrupt_previous_tts;

  document.getElementById("overlay_enabled").checked = currentConfig.overlay.enabled;
  document.getElementById("overlay_show_original").checked = currentConfig.overlay.show_original;
  document.getElementById("overlay_font_size").value = currentConfig.overlay.font_size;
  document.getElementById("overlay_bg_opacity").value = currentConfig.overlay.bg_opacity;
  document.getElementById("overlay_width").value = currentConfig.overlay.width;

  await refreshGameWindows(currentConfig.target_process);
  updateRegionBadge(currentConfig.ocr_region);
  await refreshAudioDevices(currentConfig.audio_device_name);
  await refreshTtsVoices(currentConfig.tts_voice);

  const [running, muted, locked] = await invoke("get_status");
  applyRunStatus(running);
  applyMuteStatus(muted);
  applyLockStatus(locked);

  document.querySelectorAll("input, select, textarea").forEach((el) => {
    el.addEventListener("input", () => {
      if (el.id === "tts_volume") document.getElementById("vol-val").textContent = el.value;
      if (el.id === "tts_speed") document.getElementById("speed-val").textContent = Number(el.value).toFixed(2);
      if (el.id === "tts_pitch_semitones") document.getElementById("pitch-val").textContent = formatPitchLabel(el.value);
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

document.getElementById("update-chip").addEventListener("click", () => {
  invoke("open_releases_page");
});

// ---------------- Action Buttons ----------------
document.getElementById("btn-run").addEventListener("click", async () => {
  await persistConfig();
  if (
    (currentConfig.capture_mode === "screen_ocr" || currentConfig.capture_mode === "both") &&
    !(currentConfig.ocr_region?.width >= 20 && currentConfig.ocr_region?.height >= 20)
  ) {
    document.getElementById("statusbar").textContent = "Khoanh vùng phụ đề game để tự động bắt đầu...";
    await invoke("open_region_selector");
    return;
  }
  await invoke("toggle_running");
});

document.getElementById("btn-mute").addEventListener("click", () => invoke("toggle_mute"));
document.getElementById("btn-region").addEventListener("click", () => invoke("open_region_selector"));
document.getElementById("btn-auto-region").addEventListener("click", async () => {
  await persistConfig();
  try {
    const info = await invoke("auto_detect_subtitle_region");
    document.getElementById("statusbar").textContent =
      `Đã tự khoanh vùng Sub của ${info.exe_name} (${info.rect.width}×${info.rect.height} px) và bật dịch.`;
  } catch (err) {
    document.getElementById("statusbar").textContent = String(err);
  }
});
document.getElementById("btn-refresh-windows").addEventListener("click", () => {
  refreshGameWindows(currentConfig?.target_process || "");
});
document.getElementById("btn-lock").addEventListener("click", () => invoke("toggle_overlay_lock"));
document.getElementById("btn-test").addEventListener("click", async () => {
  await persistConfig();
  await invoke("test_voice_and_overlay");
});
document.getElementById("btn-preview-ov").addEventListener("click", async () => {
  await persistConfig();
  await invoke("preview_overlay");
});
document.getElementById("btn-refresh-audio").addEventListener("click", () => {
  refreshAudioDevices(currentConfig?.audio_device_name || "");
});
document.getElementById("btn-refresh-voices").addEventListener("click", () => {
  refreshTtsVoices(currentConfig?.tts_voice || "");
});
document.getElementById("btn-clear-log").addEventListener("click", () => {
  const feed = document.getElementById("history-feed");
  feed.innerHTML = '<div class="history-empty" id="history-empty">Chưa có câu thoại nào được dịch.</div>';
  document.getElementById("hero-orig").textContent = "";
  document.getElementById("hero-trans").textContent = "Chờ hội thoại mới...";
  document.getElementById("hero-meta").textContent = "Chờ hội thoại...";
});

// ---------------- Backend Events ----------------
listen("pipeline-status", (ev) => applyRunStatus(Boolean(ev.payload)));
listen("mute-status", (ev) => applyMuteStatus(Boolean(ev.payload)));
listen("overlay-lock-status", (ev) => applyLockStatus(Boolean(ev.payload)));

listen("region-updated", (ev) => {
  if (currentConfig) currentConfig.ocr_region = ev.payload;
  updateRegionBadge(ev.payload);
  document.getElementById("statusbar").textContent =
    `Đã lưu vùng OCR (${ev.payload.width}×${ev.payload.height} px) và tự động bật dịch.`;
});

listen("target-process-updated", async (ev) => {
  const exe = String(ev.payload || "").trim();
  if (currentConfig) currentConfig.target_process = exe;
  await refreshGameWindows(exe);
  if (currentConfig) updateRegionBadge(currentConfig.ocr_region);
});

listen("audio-level", (ev) => {
  const pct = Math.max(0, Math.min(100, Math.round(Number(ev.payload) * 800)));
  document.getElementById("audio-meter").style.width = `${pct}%`;
});

listen("pipeline-error", (ev) => {
  document.getElementById("statusbar").textContent = String(ev.payload);
});

listen("subtitle", (ev) => {
  const s = ev.payload;
  const now = new Date().toLocaleTimeString("vi-VN", { hour12: false });
  document.getElementById("hero-meta").textContent = `${s.source_tag} • ${s.latency_ms} ms • ${now}`;
  document.getElementById("hero-orig").textContent = s.original_text;
  document.getElementById("hero-trans").textContent = s.translated_text;

  const empty = document.getElementById("history-empty");
  if (empty) empty.remove();

  const feed = document.getElementById("history-feed");
  const item = document.createElement("div");
  item.className = "history-item";
  item.innerHTML = `
    <div class="history-meta"><span class="history-tag">${s.source_tag} • ${s.latency_ms}ms</span>${now}</div>
    <div class="history-orig"></div>
    <div class="history-trans"></div>
  `;
  item.querySelector(".history-orig").textContent = s.original_text;
  item.querySelector(".history-trans").textContent = s.translated_text;
  feed.appendChild(item);
  feed.scrollTop = feed.scrollHeight;
});

init();
