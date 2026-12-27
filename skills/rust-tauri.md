# اسکیل: Rust و Tauri v2

## کی استفاده شود

هر وقت روی اسکلت برنامه، پل بین رابط و هسته، یا بسته‌بندی exe کار می‌کنی. مراحل ۱، ۳ و ۶ از `BUILD-STEPS.md`.

## قانون‌ها

1. Rust edition 2021 یا بالاتر. پروژه Cargo workspace است با چهار crate طبق `STRUCTURE.md`؛ crate جدید بدون دلیل نساز.
2. `xmax-core` و `xmax-harness` و `xmax-providers` هیچ وابستگی به Tauri ندارند. فقط `xmax-app` Tauri را می‌شناسد.
3. رابط HTML/CSS/JS ساده است، بدون فریم‌ورک (نه React، نه Vue). فایل‌ها: `crates/xmax-app/ui/index.html` و `styles.css` و `app.js`.
4. ارتباط رابط ← هسته با Tauri command است. ارتباط هسته ← رابط برای خروجی زنده با Tauri event است، نه polling.
5. هر command یک کار مشخص می‌کند و خطا را به‌صورت `Result<T, String>` برمی‌گرداند تا رابط نشانش دهد.
6. کد async داخل commandها با tokio اجرا می‌شود؛ هیچ‌وقت روی ترد اصلی رابط `block_on` نکن.

## مثال

دستور Tauri در `crates/xmax-app/src/main.rs`:

```rust
#[tauri::command]
async fn send_prompt(app: tauri::AppHandle, prompt: String, harness: String, model: String) -> Result<(), String> {
    // اجرای هارنس در پس‌زمینه و فرستادن هر رویداد به رابط
    tauri::async_runtime::spawn(async move {
        // ... اجرای CLI و خواندن خط‌به‌خط stdout (اسکیل async-cli)
        // app.emit("harness-event", event).ok();
    });
    Ok(())
}
```

سمت رابط در `app.js`:

```js
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
await listen("harness-event", (e) => appendToChat(e.payload));
await invoke("send_prompt", { prompt, harness, model });
```

بسته‌بندی exe ویندوز:

```powershell
cargo tauri build
# خروجی: target/release/xmax.exe و نصب‌کننده در target/release/bundle/
```

## دام‌های رایج

- **Tauri v1 و v2 را قاطی نکن.** در v2 مسیرها عوض شده‌اند: `window.__TAURI__.core.invoke` درست است، نه `window.__TAURI__.invoke`. قبل از نوشتن کد رابط، نسخه‌ی نصب‌شده را با `cargo tauri --version` چک کن.
- اگر command طولانی روی ترد اصلی اجرا شود، پنجره فریز می‌شود. کار طولانی همیشه `spawn` می‌شود و نتیجه با event می‌آید.
- `tauri.conf.json` باید مسیر رابط (`frontendDist`) را درست نشان دهد وگرنه پنجره سفید می‌آید.
- روی ویندوز، اجرای CLIها ممکن است پنجره‌ی کنسول سیاه باز کند؛ موقع spawn پرچم `CREATE_NO_WINDOW` را ست کن (اسکیل async-cli).
- قبل از `cargo tauri build` حتماً `cargo build` معمولی سبز باشد؛ خطای کامپایل را در مرحله‌ی بسته‌بندی دنبال نکن.
