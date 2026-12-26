# DeepSeek Focus 1.0.3 — Các thay đổi trên nhánh dev-sky

So với `main` tại `38a42e6`, commit `4760dd2` trên `dev-sky` thay đổi 41 tệp, thêm 3.875 dòng và xóa 312 dòng. Phiên bản ứng dụng vẫn là 1.0.3.

Người dùng có thể chat ngay khi chưa mở dự án, giữ nhiều phiên ChatGPT cùng lúc, phân biệt các tài khoản bằng biệt danh và xem hạn mức ngay cạnh model khi có dữ liệu.

## 1. Chat khi chưa mở dự án

- Mở cửa sổ mới bằng **Ctrl + Shift + N**, chọn **Chat without project**, chọn model và nhập câu hỏi.
- Chế độ **Chat only** dùng ô nhập **Ask anything...**. Nút **+** tạo cuộc trò chuyện mới. Nút **Open Project** mở trình chọn dự án.
- Khi chưa mở thư mục, ứng dụng dùng agent tích hợp, để trống danh sách thư mục làm việc và không cung cấp công cụ cho model. Agent không tự dùng thư mục cá nhân làm thư mục dự án.
- Terminal và agent bên ngoài vẫn yêu cầu dự án. Khi đã mở dự án, giao diện giữ các tùy chọn làm việc với mã nguồn.

## 2. Quản lý tài khoản và workspace

Mở **All Sign-In Options** hoặc vào **Settings → AI → LLM Providers → Accounts**.

| Thao tác | Cách dùng |
| --- | --- |
| Kết nối ChatGPT lần đầu | Chọn **+ Sign in with ChatGPT**, sau đó đăng nhập trên trình duyệt. |
| Thêm tài khoản hoặc workspace | Chọn **+ Add account**, nhập biệt danh và chọn **Create account**. Dùng **Other Account** cho tài khoản khác hoặc **Other Workspace** cho workspace khác. |
| Thêm API key | Chọn dịch vụ → **+ Add account** → đặt biệt danh → **Create account** → nhập khóa → **Save key**. |
| Đổi biệt danh | Chọn hồ sơ → sửa **Nickname** → **Save nickname**. Tên dài tối đa 40 ký tự và không được trùng trong cùng dịch vụ. |
| Xóa hồ sơ | Chọn **Remove account** và xác nhận. Ứng dụng xóa hồ sơ và thông tin đăng nhập đã lưu tương ứng trên máy. Tài khoản trực tuyến và lịch sử chat được giữ lại. |

- Accounts chỉ hiện hồ sơ ChatGPT đã thêm hoặc phiên đã kết nối. Hai mục trống **ChatGPT 1** và **ChatGPT 2** đã được bỏ. Ứng dụng vẫn đọc được các phiên từ phiên bản cũ.
- Có thể giữ nhiều tài khoản ChatGPT và nhiều workspace của cùng một tài khoản. Tên workspace được lấy tự động khi có dữ liệu. Nếu đặt biệt danh `sky`, giao diện dùng **ChatGPT (sky)** thay cho tên workspace dài.
- Các dịch vụ hỗ trợ nhiều API key gồm OpenAI, Anthropic, DeepSeek, Google AI, Mistral, OpenRouter, Vercel AI Gateway, xAI, OpenCode và các endpoint tùy chỉnh tương thích OpenAI hoặc Anthropic.
- Mỗi hồ sơ bổ sung có mã riêng. Các khóa được lưu tách theo tài khoản và endpoint, kể cả khi dùng chung URL. Đổi biệt danh giữ nguyên liên kết đến phiên, khóa và model.
- VNCheater giữ cơ chế đăng nhập hiện có. Bản cập nhật này chưa hỗ trợ nhiều tài khoản VNCheater.

## 3. Chọn model và xem hạn mức

Danh sách model hiển thị tên nhà cung cấp và biệt danh để phân biệt các tài khoản cùng cung cấp một model. Khi có đủ dữ liệu, ứng dụng hiển thị phần trăm còn lại cạnh model và trong Accounts. Mở **Quota** để xem chi tiết.

| Dịch vụ | Dữ liệu có thể xem |
| --- | --- |
| ChatGPT | Hạn mức theo từng phiên và workspace, phần trăm còn lại và thời điểm đặt lại khi dịch vụ trả về. |
| VNCheater | Giới hạn theo model và tài khoản. Khi có nhiều giới hạn, giao diện dùng tỷ lệ còn lại thấp nhất. |
| GitHub Copilot Chat | Hạn mức yêu cầu cao cấp hoặc trạng thái không giới hạn, tùy gói. |
| DeepSeek API, Vercel AI Gateway | Số dư do dịch vụ cung cấp. |
| OpenRouter | Giới hạn riêng của khóa và số dư tài khoản nếu khóa có quyền xem. |
| OpenAI API, Anthropic, Mistral, xAI và endpoint tương thích | Giới hạn từ thông tin phản hồi API. Có thể cần gửi yêu cầu trước khi thấy số liệu. |
| Google AI, OpenCode, Amazon Bedrock, SuperGrok | Liên kết tới trang quản lý của nhà cung cấp. |

**Lưu ý:** Các khóa dùng chung tài khoản có thể dùng chung ngân sách. Ứng dụng không tự chia ngân sách, tự chuyển tài khoản khi hết hạn mức hoặc coi dữ liệu chưa có là 0%.

## 4. Giao diện và xử lý lỗi

- Nhóm các phương thức kết nối theo ChatGPT, dịch vụ đăng nhập bằng tài khoản, dịch vụ API key và model chạy trên máy.
- Cập nhật trạng thái đăng nhập dựa trên nhà cung cấp đã xác thực. Hiện dấu xác nhận kết nối và thông tin hạn mức khi có.
- Sửa lỗi nền trắng, chữ sáng khó đọc khi mở **All Sign-In Options**. Cửa sổ Settings có nền đặc theo theme khi bật hình nền, còn cửa sổ chính giữ hiệu ứng trong suốt.
- Chuyển lỗi ghi hoặc xóa API key về giao diện quản lý tài khoản để người dùng biết khi thao tác thất bại.

## 5. Build trên Windows x64

Nhấp đúp [build.bat](build.bat) ở thư mục gốc để chọn cấu hình hoặc chạy từ CMD.

| Lệnh | Kết quả |
| --- | --- |
| `build.bat debug` | `target\debug\deepseek.exe` |
| `build.bat release` | `target\deepseek-artifacts\release\deepseek.exe` |
| `build.bat both` | Build Debug trước, sau đó build Release Stable. |

Thêm `--offline` nếu máy đã có đủ thư viện trong cache Cargo. Ví dụ, `build.bat both --offline` dùng cache cho cả hai cấu hình.

Script tự tìm MSVC và Windows SDK, giới hạn Cargo ở hai tác vụ đồng thời và tách thư mục đầu ra. Bản Release chạy trực tiếp từ thư mục `release`. Giữ các thư mục phụ để terminal và video hoạt động. Các lệnh trên không tạo `Setup.exe`.

## 6. Kiểm tra và giới hạn

- Đã build và kiểm tra khởi động Debug và Release bằng hồ sơ tạm. Lần sửa nền Settings cuối cùng đã được build và kiểm tra trực tiếp trên Release.
- Đã kiểm tra với dữ liệu giả việc tách khóa, giữ mã tài khoản khi đổi tên, xóa một hồ sơ mà vẫn giữ hồ sơ còn lại và khôi phục phiên ChatGPT cũ.
- Sáu bài kiểm tra giao diện đã qua cho luồng chat độc lập, lời nhắc trong ô nhập, bản nháp và chọn agent. Bài kiểm tra gửi câu hỏi dùng model giả và xác nhận yêu cầu không kèm công cụ.
- Chưa kiểm thử đăng nhập và hạn mức bằng tài khoản thật trên toàn bộ dịch vụ. Các lỗi log về Anthropic thiếu khóa, Ollama chưa chạy và GPUI khi xử lý chuột vẫn cần theo dõi.
