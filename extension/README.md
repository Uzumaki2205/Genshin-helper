# Genshin Helper — Browser Extension Control Center (MV3, v5.8.4)

*Bilingual Guide: **English** below · **Tiếng Việt** further down.*

---

## English

Manifest V3 extension for **Google Chrome**, **Microsoft Edge**, **Brave**, and **Firefox** (`140+` signed `.xpi`). Acts as the Control Center, **6-Way Cross-Map Progress Importer** (`HoYoLAB ↔ AppSample ↔ Kongying`), and live bridge across **HoYoLAB Interactive Map**, **AppSample Genshin Map**, and **Kongying Tavern v3**:

- **Zero-Clutter Map Surface:** All controls, toggles, keyboard + controller hotkey customization, cross-map importer, and diagnostics live inside the **Extension Popup**. Only the dual-rotation player arrow, 4-corner target reticle, manual location controls, auto-fading mini-toasts, and diagnostic modal render over the map.
- **Zero-Throttle Background Sync:** `/poll?since=<seq>` runs inside the MV3 background context (`background.js`; a Service Worker in Chromium and a non-persistent event page in Firefox), keeping position sync and Mini-HUD updates responsive even when the browser tab is hidden behind the game.
- **Power Badge States:**
  - `ON` (Green): Desktop engine active.
  - `ZZZ` (Amber): Engine paused in Standby (0% CPU); click **ON** in Popup to resume immediately.
  - `OFF` (Red): Desktop App exited; click **ON** in Popup to wake automatically via Native Messaging (`com.genshinhelper.host` — pre-registered by the Windows Setup Installer for Chrome, Edge, Brave, and Firefox, or via `scripts/register_dev_native_host.ps1` for dev builds).
- **Off-Store Installation on Chrome / Edge / Brave (`extension/`):**
  1. Open `chrome://extensions` (or `edge://extensions` / `brave://extensions`).
  2. Enable **Developer mode**, click **Load unpacked**, and select the **`extension/` folder itself** (default `C:\Program Files\Genshin Helper\extension`; pinned Extension ID: `nfkijdoblmphmdljfogooajhbldkeojh`). Do **not** pick an individual file inside it.
  3. Pin the **Genshin Helper compass icon** to your toolbar and refresh any open interactive map tabs (`F5`).

### Firefox (`140+`)

1. **Recommended (Permanent Signed `.xpi`):** Download `GenshinHelper-Firefox-v5.8.4.xpi` from [GitHub Releases](https://github.com/tuanminh26596/Genshin-helper/releases/latest) and drag it onto Firefox (or open `about:addons` → gear icon → **Install Add-on From File...**). The Windows Setup Installer already registers `com.genshinhelper.host` for Firefox (`genshin-helper@tuanminh26596.github.io`), so the Popup **ON/OFF** button works out of the box.
2. **Temporary Dev Fallback (`128+`):** Open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on**, and select `extension/manifest.json`.
3. Open HoYoLAB, AppSample, or Kongying Tavern and pin the extension to your toolbar.

Firefox MV3 treats `host_permissions` as optional. After loading, check the add-on's permissions and allow access to the map sites if sync does not start. `activeTab` is used only for diagnostic viewport capture.

The Firefox add-on ID is `genshin-helper@tuanminh26596.github.io` (declared in `browser_specific_settings.gecko.id`). Firefox uses `background.scripts`; Chromium uses `background.service_worker`, so the same `extension/` directory works in both.

---

## Tiếng Việt

Tiện ích mở rộng Manifest V3 cho **Google Chrome**, **Microsoft Edge**, **Brave** và **Firefox** (`140+` bản `.xpi` đã ký), đóng vai trò trung tâm điều khiển (**Control Center**), **Đồng bộ tiến độ 6 chiều** (`HoYoLAB ↔ AppSample ↔ Kongying`) và cầu nối trực tiếp cho **HoYoLAB Interactive Map**, **AppSample Genshin Map** & **Kongying Tavern v3**:

- **Bề mặt bản đồ sạch 100%:** Toàn bộ công tắc, phím tắt bàn phím + tay cầm chống xung đột, công cụ đồng bộ đa bản đồ và chẩn đoán đều nằm gọn trong **Extension Popup**.
- **Chạy ngầm không giảm nhịp:** Vòng lặp `/poll?since=<seq>` chạy trong background MV3 (`background.js`; Service Worker trên Chromium và event page trên Firefox), nên vẫn đồng bộ tức thời ngay cả khi tab bản đồ bị cửa sổ game che khuất trên 1 màn hình.
- **Các trạng thái nguồn trên thanh công cụ:**
  - `ON` (Xanh lá): Desktop Engine đang chạy bình thường.
  - `ZZZ` (Vàng hổ phách): Đang tạm nghỉ Standby (0% CPU) — bấm **BẬT** trong Popup để bật lại tức thì.
  - `OFF` (Đỏ): Desktop App đã thoát hẳn — bấm **BẬT** để tự khởi chạy qua Native Messaging (`com.genshinhelper.host`, được bộ cài Windows đăng ký sẵn cho cả Chrome, Edge, Brave và Firefox, hoặc qua `scripts/register_dev_native_host.ps1`).
- **Cài đặt trên Chrome / Edge / Brave (`extension/`):**
  1. Mở `chrome://extensions` (hoặc `edge://extensions` / `brave://extensions`).
  2. Bật **Developer mode** → nhấn **Load unpacked** → chọn đúng **thư mục `extension/`** (mặc định `C:\Program Files\Genshin Helper\extension`; giữ nguyên ID cố định `nfkijdoblmphmdljfogooajhbldkeojh`). Không chọn file lẻ bên trong.
  3. Ghim **biểu tượng la bàn Genshin Helper** lên thanh công cụ và bấm **F5** tải lại các tab bản đồ đang mở.

### Firefox (`140+`)

1. **Khuyên dùng (Bản `.xpi` đã ký cài cố định):** Tải `GenshinHelper-Firefox-v5.8.4.xpi` từ [GitHub Releases](https://github.com/tuanminh26596/Genshin-helper/releases/latest) rồi kéo thả vào Firefox (hoặc mở `about:addons` → biểu tượng bánh răng → **Install Add-on From File...**). Bộ cài Windows đã đăng ký sẵn Native Messaging (`com.genshinhelper.host`) cho Firefox (`genshin-helper@tuanminh26596.github.io`), nên nút **BẬT/TẮT** trong Popup hoạt động ngay.
2. **Nạp tạm để test/dev (`128+`):** Mở `about:debugging#/runtime/this-firefox`, chọn **Load Temporary Add-on** và trỏ tới `extension/manifest.json`.
3. Mở HoYoLAB, AppSample hoặc Kongying Tavern và ghim extension lên thanh công cụ.

Firefox MV3 xem `host_permissions` là tùy chọn. Sau khi tải extension, kiểm tra quyền của add-on và cho phép truy cập các trang bản đồ nếu đồng bộ không tự chạy. `activeTab` chỉ dùng để chụp viewport chẩn đoán.

Firefox dùng add-on ID `genshin-helper@tuanminh26596.github.io` (khai báo trong `browser_specific_settings.gecko.id`). Firefox dùng `background.scripts`, Chromium dùng `background.service_worker`, nên cùng thư mục `extension/` chạy được trên cả hai.
