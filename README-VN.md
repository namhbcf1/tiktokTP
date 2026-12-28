# tiktokTP — bản fork tiếng Việt

[![Tải bản mới nhất](https://img.shields.io/github/v/release/namhbcf1/tiktokTP?label=t%E1%BA%A3i%20b%E1%BA%A3n%20m%E1%BB%9Bi%20nh%E1%BA%A5t)](https://github.com/namhbcf1/tiktokTP/releases/latest)

**Tải bản mới nhất:** <https://github.com/namhbcf1/tiktokTP/releases/latest>

`tiktokTP` là bản fork tiếng Việt của [TikTok LIVE Studio Lite](https://github.com/hayzeedsukacuking/tiktok-studio-lite) (tác giả gốc: **hayzeedsukacuking**), phát hành theo giấy phép **GPL-3.0-only**. Toàn bộ giấy phép và thông báo gốc trong [`LICENSE`](LICENSE) và [`NOTICE`](NOTICE) được giữ nguyên.

## Tải về và tự động cập nhật

Mỗi bản phát hành tại [Releases](https://github.com/namhbcf1/tiktokTP/releases/latest) gồm:

| Tệp | Mục đích |
| --- | --- |
| `tiktokTP.exe` | Tệp thực thi Windows x64 (bản build release, dùng cho cài đặt đã có sẵn runtime/bridge) |
| `latest.json` | Manifest cho tính năng tự động cập nhật trong ứng dụng (`version`, `tag`, `url`, `sha256`, `size`, `notes`) |
| `SHA256SUMS.txt` | Mã băm SHA-256 để kiểm tra thủ công |

> **Lưu ý:** từ **v1.8.1**, `tiktokTP.exe` là **một tệp duy nhất tự chứa payload bridge** (bridge JS, script trích schema MediaSDK, stage_runtime.ps1 đã nhúng trong exe). Trên máy mới không có workspace, chỉ cần đặt `tiktokTP.exe` vào một thư mục ghi được (ví dụ `Desktop\tiktokTP\`) rồi chạy: exe tự giải nén payload vào `%LOCALAPPDATA%\tiktokTP\app` và tải engine TikTok trực tuyến vào `%LOCALAPPDATA%\tiktokTP\app\.runtime` khi bạn bấm **Download** trong hộp thoại TikTok LIVE Engine Setup. Bản cài cũ có sẵn `.runtime`/`bridge` vẫn được dùng như trước; không cần chép thư mục `src` của máy dev.

### Cách hoạt động

- Khi mở **Trung tâm điều khiển tiktokTP** (`tiktokTP.exe` không tham số hoặc `--control`), ứng dụng tự kiểm tra bản mới trên GitHub ở nền tảng chạy nền, không làm treo giao diện.
- Khi có bản mới, nút **“Cập nhật lên vX.Y.Z”** xuất hiện ở góc phải tiêu đề. Bấm vào để tải; nút hiển thị **“Đang tải 42%”**, sau đó xác minh kích thước, header `MZ` và SHA-256 rồi tự cài đặt và khởi động lại.
- Người dùng chủ yếu mở trực tiếp `--profile=1|2|3` vẫn được kiểm tra ở nền; khi có bản mới, thanh trạng thái hiện nút **“Cập nhật lên vX.Y.Z”**. Vào **Help → Check for Updates…** để mở hộp thoại cập nhật bất cứ lúc nào (kể cả khi đang offline để thử lại).
- Tệp mới được tải về `%LOCALAPPDATA%\tiktokTP\update\pending.exe`. Một tiến trình helper tách rời chờ cửa sổ hiện tại đóng, thay `tiktokTP.exe` (ưu tiên thay thế trực tiếp; nếu P1/P2/P3 khác đang khóa tệp đang chạy thì đổi tên bản cũ thành `.old` rồi đặt bản mới vào chỗ cũ), dọn bản cũ và khởi động lại đúng tham số ban đầu (`--profile=N` được giữ nguyên).
- Cập nhật **không** đụng tới `.runtime`, `.userdata`, cấu hình hồ sơ, dữ liệu bridge hay `TP Audio Router`; chỉ thay tệp thực thi. Ứng dụng từ chối cài đặt nếu thiếu SHA-256 hoặc hash/kích thước không khớp.
- Có thể tắt kiểm tra tự động bằng biến môi trường `TTL_NO_UPDATE_CHECK=1`. Log cập nhật nằm tại `%LOCALAPPDATA%\tiktokTP\update\update.log`.
- Nếu đang LIVE hoặc đang ghi hình, hộp thoại sẽ yêu cầu dừng trước khi cập nhật để không gián đoạn buổi phát.

## Cách chạy

| Lệnh | Kết quả |
| --- | --- |
| `tiktokTP.exe` | Mở **Trung tâm điều khiển GPUI Kit** (3 thẻ hồ sơ P1/P2/P3) |
| `tiktokTP.exe --control` | Mở Trung tâm điều khiển |
| `tiktokTP.exe --profile=1` (hoặc `2`, `3`) | Mở studio egui hiện có cho hồ sơ tương ứng (P1/P2/P3) |
| `tiktokTP.exe --self-check` | Chạy kiểm tra headless, không mở giao diện |

## Tính năng của bản fork v1.10.1

- **Sửa Auto-Adapt làm mờ live (v1.10.1)**: không cắt bitrate khi CPU cao nhưng encoder vẫn giữ 60 FPS; chỉ giảm từng bậc 8000 → 6000 → 4500 → 4000 kbps khi FPS tụt thật hoặc upload sụp, rồi tự hồi về 8000 kbps sau 30 s ổn định. Live 1080p60 luôn giữ đúng độ nét đã cấu hình khi đường truyền và encoder khỏe.

- **Logo thương hiệu TP trong app**: Trung tâm điều khiển dùng logo TP thay ô chữ "t"; icon exe, icon cửa sổ studio và taskbar dùng cùng logo (nhúng sẵn trong exe, không phụ thuộc runtime).

- **Nút "Báo lỗi" lên Cloudflare**: trên thanh trạng thái studio và trong `Help → Report Error to Cloudflare...`; gửi lỗi hiện tại + toàn bộ dòng ERROR/WARN gần đây của studio-lite và MediaSDK lên worker `lanstream-logs.bangachieu2.workers.dev` (đã che token/cookie/query string). Xem bảng điều khiển tại chính địa chỉ worker đó.

- **Exe tự chứa, chạy độc lập trên máy mới**: `tiktokTP.exe` nhúng sẵn payload bridge (~4.7 MB), tự giải nén vào `%LOCALAPPDATA%\tiktokTP\app` khi không có workspace bên cạnh và tải engine TikTok online; không cần chép thư mục `src`/`.runtime` từ máy khác. Bản dev có `bridge/` cạnh exe vẫn giữ nguyên hành vi cũ.

- **Trung tâm điều khiển GPUI Kit**: cửa sổ tối gọn với 3 thẻ hồ sơ, hiển thị trạng thái thật của từng phiên (`tiktokTP [P1]`…), nút mở/focus phiên, mở cả 3 phiên, trạng thái engine và phiên bản ứng dụng.
- **Đa hồ sơ P1/P2/P3**: mỗi hồ sơ có tiến trình, cửa sổ và dữ liệu người dùng riêng (P2/P3 dùng `.userdata/profiles/pN`); vẫn giữ tương thích dữ liệu P1.
- **Cầu PCM TP Audio Router**: bổ sung đường truyền PCM giữa studio và TP Audio Router, cùng **3 camera ảo** phục vụ các phiên P1/P2/P3.
- **Discord voice (chỉ tiếng) — chỉ cần dán token**: tab **Settings → Discord** trong studio — dán Bot Token một lần; app tự tìm server/kênh voice bot có quyền vào và tự chọn kênh (ưu tiên kênh đã lưu → tên live/stream/tiktok → kênh đầu tiên), có nút **Mời bot vào server** và tùy chọn **Tự động vào kênh khi mở phiên**. Bot phát đúng mix mic + tiếng LANStream của phiên P1/P2/P3 (không có hình, không phải Go Live). Discord không có đăng nhập QR để lấy Bot Token; app chỉ dùng bot token chính thức, không dùng self-bot. Xem [`DISCORD-VOICE-HUONG-DAN.md`](../DISCORD-VOICE-HUONG-DAN.md) tại workspace.
- **Tự động cập nhật trong ứng dụng**: kiểm tra GitHub Releases, tải và xác minh SHA-256, tự thay thế tệp thực thi khi các phiên khác đang chạy, rồi khởi động lại.
- **Giữ nguyên tính năng upstream**: scenes/sources, cửa sổ preview, audio mixer, live feed/alert, studio mode, Extension Hub, Mobile Cast, ghi hình, LIVE summary, nhập/xuất OBS và toàn bộ tính năng của TikTok LIVE Studio Lite v1.6.5.

Xem chi tiết thay đổi tại [`CHANGELOG.md`](CHANGELOG.md).

## Ghi công và giấy phép

- Dự án gốc: **TikTok LIVE Studio Lite** — <https://github.com/hayzeedsukacuking/tiktok-studio-lite> (tác giả **hayzeedsukacuking**), giấy phép **GPL-3.0-only**.
- Bản fork này được phát hành theo **GPL-3.0-only**; xem [`LICENSE`](LICENSE) và [`NOTICE`](NOTICE). Mã nguồn đầy đủ nằm tại <https://github.com/namhbcf1/tiktokTP>.
- `tiktokTP` là bản fork không chính thức, không liên kết với TikTok, ByteDance hay tác giả upstream. TikTok LIVE Studio là thương hiệu của chủ sở hữu tương ứng.
