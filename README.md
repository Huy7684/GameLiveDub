# GameLiveDub — Dịch & Lồng tiếng Game Trực tiếp cho Windows

**GameLiveDub** là ứng dụng Windows viết bằng **Rust + Tauri v2 (Edge WebView2)** siêu nhẹ (~6 MB `.exe`), hỗ trợ **dịch phụ đề màn hình (Windows Native OCR / Vision)** và **nghe & lồng tiếng trực tiếp giọng nói trong game (WASAPI Loopback + TTS)**.

---

## Điểm nổi bật phiên bản Rust + Tauri v2

- **Siêu nhẹ & khởi động tức thì:** Biên dịch native bằng Rust (`LTO` + `strip`), nhúng UI trực tiếp không cần Python hay Node.js runtime.
- **Giao diện Liquid Glass thật:** Kính mờ Acrylic nền Windows 11 kết hợp CSS `backdrop-filter: blur()`, phản quang theo con trỏ chuột, thanh trượt pill mượt và hiệu ứng nhún lò xo + gợn sóng khi bấm mọi nút.
- **Windows Native OCR trực tiếp trong bộ nhớ (WinRT `Windows.Media.Ocr`):** Tốc độ đọc phụ đề siêu nhanh, không tốn subprocess.
- **WASAPI Audio Loopback (`cpal`):** Bắt thẳng âm thanh game, ngắt câu thông minh (VAD), chống vọng lặp (**Echo Gate**), lồng tiếng mượt qua `rodio`.
- **Overlay nổi Liquid Glass xuyên chuột:** Tích hợp `contentProtected` (ẩn khỏi OCR chụp màn hình để không bao giờ tự đọc lại phụ đề dịch).
- **Phím tắt toàn cục:** `F8` Bật/Tắt • `F9` Tắt tiếng lồng tiếng • `F10` Khoanh vùng Sub OCR • `F11` Khóa/Mở khóa Overlay.

---

## Cách bấm Build ra `.exe` trên GitHub Actions (Chỉ build khi bạn bấm)

1. Vào tab **Actions** trên GitHub: https://github.com/Huy7684/GameLiveDub/actions
2. Chọn **Build Windows EXE (Rust + Tauri v2)** -> bấm **Run workflow**.
3. Đợi runner `windows-latest` chạy `cargo test` và `cargo build --release`.
4. Vào mục **Releases** để tải thẳng file **`GameLiveDub-v2.0.<số_build>.exe`** (không cần giải nén `.zip`).

---

## Build thử trên máy Windows (Nếu đã cài Rust + MSVC Build Tools)

```powershell
cargo test --manifest-path src-tauri/Cargo.toml
cargo build --release --manifest-path src-tauri/Cargo.toml
```

File đầu ra: `src-tauri\target\release\GameLiveDub.exe`.
