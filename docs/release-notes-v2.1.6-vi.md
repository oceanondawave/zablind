# Điểm mới trong Zablind v2.1.6

Bản cập nhật v2.1.6 khắc phục triệt để lỗi khóa bàn phím trên một số máy Windows 64-bit, đồng thời tối ưu toàn diện từ bộ cài, tiến trình nền đến Zalo PC 26.11.12 để chạy nhẹ và mượt hơn rõ rệt trên máy cấu hình yếu.

---

## 1. Sửa triệt để lỗi khóa bàn phím sau khi cài
* **Sửa lỗi hook bàn phím 64-bit (`WH_KEYBOARD_LL`):** Khai báo chuẩn kiểu 64-bit (`LRESULT`, `HHOOK`, `WPARAM`, `LPARAM`) và bọc an toàn quanh `CallNextHookEx` trong `ZablindCallHandler`, chấm dứt hoàn toàn tình trạng tràn số địa chỉ bộ nhớ gây nuốt toàn bộ phím bấm trên một số máy Windows 64-bit.

## 2. Tối ưu Zalo & Zablind siêu nhẹ, siêu mượt
* **Tối ưu tiến trình Zalo (Electron/Chromium):** Bật `process-per-site`, giới hạn `renderer-process-limit=2`, giới hạn V8 heap (`--max-old-space-size=384 --optimize-for-size`), tắt telemetry/crashpad/component-update thừa của Chromium, giới hạn cache đĩa ở 32 MB và tự động thu hồi RAM nhàn rỗi (`SetProcessWorkingSetSize`) khi chạy nền để giảm mạnh RAM chiếm dụng của Zalo. Chèn CSS tăng tốc phản hồi giao diện tức thì (`0.01ms`, tắt cuộn mượt gây giật).
* **Tối ưu Zablind DOM Observer:** Chuyển cơ chế theo dõi giao diện sang xử lý theo lô (`batch`), chỉ quét đúng phần tử mới xuất hiện thay vì quét lại toàn trang liên tục, loại bỏ vòng lặp đọc `innerText` gây reflow nặng và bỏ ghi log đĩa khi bấm phím.
* **Giảm mạnh CPU nền của `ZablindCallHandler`:** Loại bỏ việc đọc command-line của toàn bộ tiến trình Windows mỗi giây khi máy đang rảnh.
* **Viết lại hoàn toàn `ZablindCallHandler` và `ZablindInstaller` bằng Rust bản địa (Native Rust):** Loại bỏ hoàn toàn Python/PyInstaller, giúp dung lượng bộ cài giảm từ ~73 MB xuống chỉ còn ~1.9 MB, `ZablindCallHandler.exe` còn ~0.94 MB (~1–8 MB RAM khi chạy nền), mở lên tức thì không cần giải nén tạm và xác thực chữ ký VNG trực tiếp qua Win32 API.

## 3. Lưu ý phiên bản Zalo tương thích
* Zablind v2.1.6 tiếp tục tự động cài và giữ **Zalo 26.11.12** (với link dự phòng ổn định trên GitHub Releases và `download.com.vn`), tự động chặn Zalo tự cập nhật lên bản bị khóa (`26.11.20+`).
