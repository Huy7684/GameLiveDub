# GameLiveDub — Dịch & Lồng tiếng Game Trực tiếp cho Windows

**GameLiveDub** là ứng dụng Windows mã nguồn mở (MIT) viết bằng **Rust + Tauri v2 (Edge WebView2)** siêu nhẹ (~6 MB `.exe`), hỗ trợ **dịch phụ đề màn hình (Windows Native OCR / Vision)** và **nghe & lồng tiếng trực tiếp giọng nói trong game (WASAPI Loopback + TTS)**.

---

## Tính năng chính

- **Windows Native OCR trực tiếp trong bộ nhớ (WinRT `Windows.Media.Ocr`):** Miễn phí, chạy offline cực nhanh, tự động phát hiện thay đổi khung hình phụ đề.
- **Dịch & Lồng tiếng miễn phí 100% cho Screen OCR:** Dùng **Google Translate** + **Google TTS** qua `rodio`, không cần API key.
- **Audio Loopback (`cpal` WASAPI):** Bắt thẳng âm thanh game, ngắt câu thông minh (VAD), chống vọng lặp (**Echo Gate**), hỗ trợ Groq Whisper / OpenAI Whisper / Gemini Audio.
- **Overlay nổi xuyên chuột:** Tích hợp `contentProtected` (ẩn khỏi OCR chụp màn hình để không tự đọc lại phụ đề dịch).
- **Phím tắt toàn cục:** `F8` Bật/Tắt • `F9` Tắt tiếng lồng tiếng • `F10` Khoanh vùng Sub OCR • `F11` Khóa/Mở khóa Overlay.

---

## Cách bấm Build ra `.exe` trên GitHub Actions

1. Vào tab **Actions** -> **Build Windows EXE (Rust + Tauri v2)**: https://github.com/Huy7684/GameLiveDub/actions
2. Bấm **Run workflow** (chọn `patch` / `minor` / `major`, workflow tự động cộng phiên bản từ Release mới nhất).
3. Vào mục **Releases** để tải trực tiếp file **`GameLiveDub-vX.Y.Z.exe`**.

---

## Cấu hình Ký số Tự động (SignPath Foundation — Miễn phí cho Open Source)

Workflow [build-windows.yml](.github/workflows/build-windows.yml) đã tích hợp sẵn bước tự ký số cho Windows `.exe` để không bị Smart App Control chặn:

1. Đăng ký chương trình Open Source miễn phí tại: https://about.signpath.io/product/open-source (liên kết repo `Huy7684/GameLiveDub`).
2. Trong SignPath, lấy **API Token**, **Organization ID**, **Project Slug** (mặc định `gamelivedub`), **Signing Policy Slug** (mặc định `release-signing`).
3. Vào GitHub Repo -> **Settings -> Secrets and variables -> Actions**:
   - **Secrets:** thêm `SIGNPATH_API_TOKEN` (và `SIGNPATH_ORG_ID` nếu muốn để ở Secrets).
   - **Variables (tùy chọn):** `SIGNPATH_ORG_ID`, `SIGNPATH_PROJECT_SLUG`, `SIGNPATH_POLICY_SLUG`.
   *(Hoặc nếu dùng chứng chỉ `.pfx` riêng, chỉ cần thêm 2 Secrets: `WINDOWS_SIGN_PFX_BASE64` và `WINDOWS_SIGN_PFX_PASSWORD`).*
4. Từ lần bấm **Run workflow** tiếp theo, file `GameLiveDub-vX.Y.Z.exe` xuất ra trong **Releases** sẽ tự động có chữ ký số hợp lệ.

---

## Code Signing Policy

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).
All release binaries are built exclusively on GitHub Actions from the `main` branch of `Huy7684/GameLiveDub` and submitted to SignPath for signing without manual local modification.

## Privacy Policy

GameLiveDub does not collect, store, or transmit telemetry or personal user data to the developer. Screen OCR runs locally via Windows Native OCR (`Windows.Media.Ocr`) by default; text or audio is only sent to external translation/TTS/AI services configured by the user (such as Google Translate/TTS or user-supplied API keys). All settings are stored locally on the user's device.
