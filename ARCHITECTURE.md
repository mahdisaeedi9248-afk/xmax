# XMAX — معماری دقیق

این فایل قرارداد فنی بین لایه‌هاست. ایجنت سازنده امضاها و مدل داده را عیناً پیاده می‌کند؛ تغییرشان فقط با دلیل و گزارش.

## جریان داده

```
کاربر
  │  تایپ دستور در باکس پرامپت + انتخاب مدل و هارنس
  ▼
رابط (xmax-app/ui — HTML/CSS/JS)
  │  Tauri command: send_prompt(session_id, text, harness_id, model_id)
  ▼
هسته (xmax-core — router)
  │  اعتبارسنجی، ساخت Message، انتخاب هارنس و مدل، ثبت در جلسه
  ▼
هارنس (xmax-harness — Claude Code یا OpenCode)
  │  اجرای headless CLI با مدل انتخاب‌شده، خواندن استریم stdout
  ▼
مدل (از پروایدر: Claude / OpenCode / Codex / Antigravity)
  │  رویدادهای استریم: متن، فراخوانی ابزار، خطا، نتیجه
  ▼
هارنس ──► هسته ──► Tauri event: stream_event ──► رابط (نمایش زنده)
```

قانون جهت وابستگی: رابط فقط هسته را می‌شناسد؛ هسته فقط traitهای هارنس و پروایدر را؛ هیچ لایه‌ای به لایه‌ی بالاتر وابسته نیست. اضافه کردن هارنس یا پروایدر جدید یعنی یک فایل جدید و ثبت در router، بدون تغییر هسته.

## trait هارنس

در `crates/xmax-harness/src/lib.rs`:

```rust
use async_trait::async_trait;
use tokio::sync::mpsc;
use xmax_core::{HarnessError, RunRequest, StreamEvent};

#[async_trait]
pub trait Harness: Send + Sync {
    /// شناسه‌ی ثابت: "claude-code" یا "opencode"
    fn id(&self) -> &'static str;

    /// نام نمایشی در رابط
    fn display_name(&self) -> &'static str;

    /// آیا CLI روی سیستم نصب و در دسترس است؟
    async fn is_available(&self) -> bool;

    /// اجرای یک پرامپت و ارسال رویدادها به کانال تا پایان اجرا.
    /// برگشت Ok یعنی فرایند تمام شد؛ خطای اجرا داخل رویدادها هم گزارش می‌شود.
    async fn run(
        &self,
        request: RunRequest,
        events: mpsc::Sender<StreamEvent>,
    ) -> Result<(), HarnessError>;

    /// لغو اجرای در حال انجام با شناسه‌ی اجرا
    async fn cancel(&self, run_id: &str) -> Result<(), HarnessError>;
}
```

پیاده‌سازی‌ها:

- `claude_code.rs` — اجرای `claude -p <prompt> --output-format stream-json --verbose --include-partial-messages --model <model>` و پارس هر خط JSON به `StreamEvent`. رد شدن ابزار به‌خاطر مجوز باید به رویداد `ToolDenied` تبدیل شود، نه سکوت.
- `opencode.rs` — اجرای `opencode run <message> --format json -m <provider/model>` و پارس NDJSON. پرامپت از آرگومان می‌آید، نه stdin.

## trait پروایدر

در `crates/xmax-providers/src/lib.rs`:

```rust
use async_trait::async_trait;
use xmax_core::{ModelInfo, ProviderError};

#[async_trait]
pub trait Provider: Send + Sync {
    /// شناسه‌ی ثابت: "claude" | "opencode" | "codex" | "antigravity"
    fn id(&self) -> &'static str;

    /// نام نمایشی گروه در کادر انتخاب مدل
    fn display_name(&self) -> &'static str;

    /// لیست مدل‌های قابل انتخاب این پروایدر
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;

    /// آیا کلید/اتصال این پروایدر معتبر است؟
    async fn validate(&self) -> Result<bool, ProviderError>;
}
```

`ModelInfo` حداقل این فیلدها را دارد: `id` (همان مقداری که به هارنس داده می‌شود، مثل `deepseek/deepseek-v4-flash`)، `display_name` و `provider_id`. رابط مدل‌ها را گروه‌بندی‌شده بر اساس پروایدر نشان می‌دهد.

## مدل داده

در `xmax-core`:

```rust
pub struct Session {
    pub id: String,              // uuid
    pub title: String,           // از اولین پرامپت ساخته می‌شود
    pub project_path: Option<String>,
    pub created_at: i64,         // unix timestamp
    pub updated_at: i64,
    pub messages: Vec<Message>,
}

pub struct Message {
    pub id: String,
    pub role: Role,              // User | Assistant | System
    pub text: String,
    pub harness_id: Option<String>,  // برای پیام دستیار
    pub model_id: Option<String>,
    pub created_at: i64,
}

pub struct RunRequest {
    pub run_id: String,
    pub session_id: String,
    pub prompt: String,
    pub model_id: String,
    pub working_dir: Option<String>,
    pub timeout_secs: u64,
}
```

رویدادهای استریم — تنها چیزی که از هارنس به رابط می‌رسد:

```rust
pub enum StreamEvent {
    Started { run_id: String },
    TextDelta { run_id: String, text: String },
    ToolCall { run_id: String, name: String, detail: String },
    ToolDenied { run_id: String, name: String, reason: String },
    Finished { run_id: String, full_text: String, cost_usd: Option<f64> },
    Failed { run_id: String, message: String },
}
```

رابط روی `TextDelta` متن را زنده اضافه می‌کند؛ روی `Finished` پیام دستیار در جلسه ذخیره می‌شود؛ روی `Failed` خطا در همان جلسه و به زبان ساده نشان داده می‌شود.

## مدیریت خطا و timeout

- هر لایه خطای خودش را با `thiserror` تعریف می‌کند: `CoreError`، `HarnessError`، `ProviderError`. خطا هرگز بلعیده نمی‌شود؛ یا به رویداد `Failed` تبدیل می‌شود یا به رابط برمی‌گردد.
- CLI نصب نباشد: `is_available` قبل از اجرا بررسی می‌شود و رابط پیام روشن نشان می‌دهد، نه خطای خام سیستم.
- هر اجرا timeout دارد (پیش‌فرض در config، قابل تنظیم). با رد شدن timeout فرایند subprocess کشته و رویداد `Failed` با دلیل timeout ارسال می‌شود.
- لغو توسط کاربر: `cancel(run_id)` فرایند را می‌کشد و جلسه در وضعیت نیمه‌کاره نمی‌ماند؛ متن تا آن لحظه با برچسب لغوشده ذخیره می‌شود.
- خروجی نامعتبر CLI (خط غیر JSON) نادیده گرفته نمی‌شود؛ در لاگ با `tracing` ثبت و شمارش می‌شود، ولی استریم را قطع نمی‌کند.

## ذخیره‌ی جلسه‌ها

- جلسه‌ها در فایل JSON در پوشه‌ی داده‌ی برنامه ذخیره می‌شوند (مسیر استاندارد Tauri app data)، یک فایل برای هر جلسه: `sessions/<id>.json`.
- ذخیره بعد از هر پیام کامل انجام می‌شود، نه وسط استریم؛ نوشتن اتمیک است (فایل موقت + rename) تا قطع برق داده را خراب نکند.
- سایدبار از همین فایل‌ها عنوان و زمان جلسه‌ها را می‌خواند؛ حذف جلسه یعنی حذف فایلش با تأیید کاربر.
- هیچ کلید یا توکنی داخل فایل جلسه ذخیره نمی‌شود.
