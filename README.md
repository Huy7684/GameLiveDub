# GameLiveDub — Dịch & Lồng tiếng Game Trực tiếp cho Windows

**GameLiveDub** là ứng dụng Windows mã nguồn mở (MIT) viết bằng **Rust + Tauri v2 (Edge WebView2)**, hỗ trợ **dịch phụ đề trực tiếp trên màn hình (PP-OCR AI offline / Windows OCR / Vision)** và **nghe & lồng tiếng giọng nói trong game (WASAPI Loopback + TTS)**.

> **Yêu cầu cấu hình & Khuyến nghị ngôn ngữ:**
> - **Hỗ trợ tốt nhất cho game Tiếng Anh:** Khuyến khích bạn chỉnh ngôn ngữ phụ đề trong game sang **Tiếng Anh (`English`)** và để ngôn ngữ nguồn là Tiếng Anh để đạt tốc độ nhận chữ nhanh nhất, ít lỗi ký tự nhất (dùng model nhận diện chuyên biệt cho Tiếng Anh `en_PP-OCRv5` nhẹ chỉ `7.48 MB` kèm bộ lọc sửa lỗi OCR chuyên dụng) và bản dịch sang Tiếng Việt tự nhiên nhất.
> - **CPU hơi khỏe:** Vì bộ nhận chữ **PP-OCR AI** mặc định chạy trực tiếp bằng CPU song song với game, máy cần **CPU hơi khỏe / đa nhân ổn** để vừa chơi game nặng vừa nhận chữ nhanh và ít độ trễ. Nếu máy CPU yếu bị chậm hoặc giật khi gánh game, bạn nên bấm **`F10` (Khoanh vùng)** giữ đúng dải sub nhỏ dưới đáy, hoặc đổi sang **Windows OCR** trong cài đặt app.

---

## Tính năng chính

- **PP-OCR AI nhúng sẵn offline (mặc định — `PP-OCRv6 Tiny Det` + `PP-OCRv5 Rec`):** Dò khung siêu nhẹ bằng `v6 Tiny` kết hợp đọc chữ chuyên sâu bằng `v5` theo từng nhóm ngôn ngữ (Anh, Nhật, Trung, Hàn, Latin), vừa nhanh hơn gấp ~3 lần vừa chuẩn phụ đề; có thêm tùy chọn **Windows OCR** (`Windows.Media.Ocr`), **Gemini Vision**, **OpenAI Vision**.
- **Tự nhận diện & khóa vùng phụ đề theo từng game:** Tự học vùng phụ đề sau 5 câu cùng vị trí (chịu được 1 dòng lạ xen kẽ), tự lọc HUD/logo/biển số góc màn hình, giữ khóa vùng riêng theo từng cửa sổ game khi Alt+Tab, kèm nút **Dò lại Sub** / **Reset mặc định**.
- **Chụp màn hình GDI cắt vùng trực tiếp & chạy AI tối đa sức mạnh:** Chụp đúng vùng cần quét, biên dịch `opt-level = 3`, dùng toàn bộ luồng CPU và nâng ưu tiên tiến trình (`HIGH_PRIORITY_CLASS`) khi dịch.
- **Dịch & Lồng tiếng miễn phí 100% (`Google Translate` + `Google TTS` qua `rodio`):**
  - Tốc độ mặc định **`1.70x`** (thanh kéo `0.80x` – `2.20x`).
  - Xử lý giọng **WSOLA (26ms)** giữ nguyên cao độ tự nhiên, hạ nhẹ tone ấm (`0.94x`) + cân bằng độ rõ phụ âm (`3.6 kHz`) để nghe nhanh vẫn rõ ràng dễ chịu, cắt khoảng lặng đầu/cuối và giới hạn hàng đợi tránh trễ nhịp game.
  - Hỗ trợ thêm **Gemini / OpenAI / Groq / Ollama** và ngữ cảnh/từ điển riêng (`Glossary`).
- **Audio Loopback (`cpal` WASAPI):** Bắt thẳng âm thanh game, ngắt câu thông minh (VAD), chống vọng lặp (**Echo Gate**), hỗ trợ Groq Whisper / OpenAI Whisper / Gemini Audio / Google Speech.
- **Overlay nổi xuyên chuột & quay màn hình được:** Cho phép OBS / quay màn hình ghi lại phụ đề overlay (`contentProtected: false`), đồng thời OCR tự động che vùng cửa sổ app & overlay để không tự đọc lại chính mình.
- **Chế độ không lưu dữ liệu (Ephemeral):** Mỗi lần mở lên luôn là cài đặt mặc định sạch sẽ; khi thoát app tự xóa toàn bộ dữ liệu tạm (`%APPDATA%\GameLiveDub`).
- **Phím tắt toàn cục:** `F8` Bật/Tắt • `F9` Tắt tiếng lồng tiếng • `F10` Khoanh vùng Sub OCR • `F11` Khóa/Mở khóa Overlay.

---

## Cách tải / Build `.exe` trên GitHub Actions

1. Vào mục **Releases** của repo để tải bản mới nhất, hoặc tự build:
2. Vào tab **Actions** -> **Build Windows EXE (Rust + Tauri v2)**: https://github.com/Huy7684/GameLiveDub/actions
3. Bấm **Run workflow** (chọn `patch` / `minor` / `major`, workflow tự động cộng phiên bản từ Release mới nhất).
4. Sau khi chạy xong, vào mục **Releases** để tải file **`GameLiveDub-vX.Y.Z.exe`** (file `.exe` portable chạy thẳng không cần cài đặt).

---

## Khắc phục lỗi không mở được app (Smart App Control / SmartScreen)

Do bản `.exe` được build trực tiếp trên GitHub Actions và **không dùng chữ ký số (unsigned)**, Windows 11/10 có thể chặn khi mở lần đầu.

### 1. Tắt Smart App Control trên Windows 11 (khi bị báo chặn không cho chạy)
Nếu Windows hiện thông báo *"Smart App Control blocked an app that may be unsafe"* và không có nút chạy tiếp:
1. Nhấn phím `Windows`, gõ **Windows Security** (*Bảo mật Windows*) và mở lên.
2. Chọn **App & browser control** (*Kiểm soát ứng dụng và trình duyệt*).
3. Bấm **Smart App Control settings** (*Cài đặt Kiểm soát ứng dụng thông minh*).
4. Chọn **Off** (*Tắt*).

> **Lưu ý của Windows 11:** Khi đã chuyển Smart App Control sang **Off**, Windows không cho bật lại trừ khi Reset hoặc cài lại Windows. Bạn hãy cân nhắc trước khi tắt.

### 2. Bỏ qua cảnh báo Windows Defender SmartScreen (*"Windows protected your PC"*)
1. Ở màn hình xanh *"Windows protected your PC"*, bấm chữ **More info** (*Thông tin thêm*).
2. Bấm nút **Run anyway** (*Vẫn chạy*).

### 3. Bỏ chặn file tải từ Internet (*Unblock*)
1. Chuột phải vào file `GameLiveDub-vX.Y.Z.exe` → chọn **Properties**.
2. Ở dưới cùng tab **General**, tích vào ô **Unblock** (nếu có) → bấm **Apply** → **OK**.

---

## Lưu ý khi dùng với game (GTA 5, game 3D Fullscreen)

- **Ưu tiên để ngôn ngữ game là Tiếng Anh:** App tối ưu sâu nhất cho phụ đề **Tiếng Anh** (từ lọc HUD/biển số 3D, sửa lỗi ký tự OCR tới tách cụm thoại chuẩn), nên hãy chuyển phụ đề game sang Tiếng Anh để dịch mượt và ít trễ nhất.
- **Nếu Overlay không hiện đè lên game:** Vào phần cài đặt đồ họa (*Graphics / Display*) trong game, chuyển **Screen Type** từ *Fullscreen* sang **Windowed Borderless** (*Không viền*). Ở chế độ *Exclusive Fullscreen*, Windows không thể vẽ cửa sổ overlay đè lên trên game.
- **Nếu chơi game nặng trên CPU yếu:** Vì `PP-OCR AI` chạy bằng CPU song song với game, hãy bấm `F10` để khoanh cố định vùng phụ đề hẹp ở cạnh dưới màn hình (giảm diện tích quét nhiều lần), hoặc đổi **Công nghệ OCR** sang `Windows OCR` để giảm tải CPU.

---

## Privacy Policy

GameLiveDub does not collect, store, or transmit telemetry or personal user data to the developer. Screen OCR runs locally on your device (`PP-OCR` ONNX / `Windows.Media.Ocr`) unless you explicitly select a cloud Vision engine; text or audio is only sent to external translation/TTS/AI services configured by you (such as Google Translate/TTS or user-supplied API keys). No settings or dialogue logs are persisted to disk after the app exits.
