<div dir="rtl">

<p align="center"><img src="xmax-logo.png" alt="XMAX" width="96" /></p>

<h1 align="center">XMAX</h1>

<p align="center">کنسول دسکتاپ سبک ویندوز برای ایجنت‌های کدنویسی — Rust + Tauri v2</p>

<p align="center"><a href="README.md">English</a> | <b>فارسی</b></p>

XMAX دو هارنس **Claude Code** (هارنس اصلی) و **OpenCode** (هارنس جایگزین) را در یک پنجره‌ی مینیمال با تم تیره‌ی ترمینالی کنار هم می‌آورد. مدل و هارنس را داخل باکس پرامپت انتخاب کنید، یک پوشه‌ی پروژه باز کنید و پاسخ ایجنت را زنده تماشا کنید. مدل‌ها از پروایدرهای Claude، OpenCode، Codex و Antigravity می‌آیند و خود برنامه سبک و سریع می‌ماند.

![پنجره‌ی اصلی XMAX](docs/screenshots/main.png)

## امکانات

- **سایدبار جلسه‌ها و پروژه‌ها** — تاریخچه‌ی جلسه‌ها، پوشه‌های اخیر پروژه و بخش زنده‌ی گیت (شاخه، فایل‌های تغییرکرده، نمایش diff).
- **باکس پرامپت با انتخابگر مدل و هارنس** — مدل‌ها گروه‌بندی‌شده بر اساس پروایدر (Claude، OpenCode، Codex، Antigravity)، جابه‌جایی هارنس بین Claude Code و OpenCode، حالت plan، منشن `@file` با چیپ‌های پیوست، ارسال/توقف.
- **خروجی زنده‌ی استریم** — متن خط‌به‌خط استریم می‌شود، فراخوانی ابزارها لیست می‌شوند و مصرف توکن و هزینه در نوار وضعیت نمایش داده می‌شود.
- **اجرای موازی** — در هر جلسه یک اجرای فعال؛ می‌توانید بین جلسه‌ها جابه‌جا شوید در حالی که بقیه‌ی اجراها ادامه دارند.
- **صفحه‌های Harness و Models** — انتخاب هارنس پیش‌فرض، روشن/خاموش کردن منابع مدل، مرور و بروزرسانی مدل‌ها.
- **تنظیمات** — هارنس پیش‌فرض، کلیدهای API هر پروایدر به‌صورت ماسک‌شده و قابل ویرایش در برنامه (ذخیره‌ی محلی، اعمال بدون ری‌استارت)، وضعیت OpenCode، تم/فونت، کلید «تأیید قبل از اجرای دستورها»، صدای خاموش.
- **راه‌اندازی CLI داخل برنامه** — Claude Code و OpenCode شناسایی می‌شوند، تیک و نسخه نمایش داده می‌شود، CLI نصب‌نشده با دستور رسمی npm نصب می‌شود (`npm install -g @anthropic-ai/claude-code` / `npm install -g @opencode/cli`) با خروجی زنده و شناسایی مجدد خودکار، و در صورت خطا خطای واقعی + دکمه‌ی Retry نمایش داده می‌شود. هارنسی که CLI‌اش نصب نیست با دلیل غیرفعال می‌شود و هارنس دیگر کار می‌کند.
- **تأیید قبل از اقدام‌ها** — دستورهای خطرناک و ویرایش فایل‌ها ردیف Approve / Deny داخل جریان چت نشان می‌دهند؛ ویرایش‌ها پیش‌نمایش diff دارند. با خاموش کردن «تأیید قبل از اجرای دستورها» اقدام‌ها خودکار تأیید می‌شوند.
- **چک‌پوینت گیت با بازگردانی یک‌کلیکی** — قبل از هر اجرای غیر plan در مخزن گیت، XMAX از working tree اسنپ‌شات می‌گیرد (بدون دست زدن به `HEAD` یا index)؛ کلیک روی `undo` زیر پرامپت فایل‌های تغییریافته را برمی‌گرداند و فایل‌های ساخته‌شده توسط اجرا را حذف می‌کند.
- **سبک** — حدود ۷۸ مگابایت حافظه‌ی خصوصی در حالت بیکار، راه‌اندازی زیر یک ثانیه، یک فایل اجرایی حدود ۱۲ مگابایتی.

## اسکرین‌شات‌ها

| تنظیمات | راه‌اندازی (یک CLI نصب نیست) |
|---|---|
| ![تنظیمات](docs/screenshots/settings.png) | ![راه‌اندازی](docs/screenshots/setup-one-missing.png) |

| تأیید دستور خطرناک | تأیید diff |
|---|---|
| ![تأیید دستور](docs/screenshots/confirm-command.png) | ![تأیید diff](docs/screenshots/confirm-diff.png) |

| بازگردانی چک‌پوینت | خطای نصب با Retry |
|---|---|
| ![بازگردانی چک‌پوینت](docs/screenshots/checkpoint-undo.png) | ![خطای نصب](docs/screenshots/install-failed.png) |

| صفحه‌ی Harness | صفحه‌ی Models |
|---|---|
| ![Harness](docs/screenshots/harness.png) | ![Models](docs/screenshots/models.png) |

## کارایی اندازه‌گیری‌شده

اندازه‌گیری‌شده روی بیلد release روی Intel Core i3-10100F، ۱۵.۹ گیگابایت رم، Windows 11 Pro (10.0.26300):

| معیار | مقدار |
|---|---|
| حافظه‌ی بیکار (private working set در Task Manager، ۳ اجرا) | 78.0 / 78.3 / 78.2 MB — میانه **78.2 MB** |
| زمان راه‌اندازی (شروع پروسه تا آماده، ۳ اجرا) | 716 / 651 / 717 ms — میانه **716 ms** |
| فایل اجرایی (`xmax-app.exe`) | **12,338,176 bytes** (11.77 MiB) |
| نصب‌کننده‌ی ویندوز (`xmax_0.1.0_x64-setup.exe`) | **4,796,104 bytes** (4.57 MiB) |
| حافظه‌ی هارنس در یک اجرای واقعی OpenCode | مجموع 233.6 MB: `opencode run` 45.0 MB + `opencode serve --stdio` 181.3 MB + `cmd.exe`/`conhost` 7.2 MB |

## نصب (ویندوز)

1. فایل `xmax_0.1.0_x64-setup.exe` را از صفحه‌ی [Releases](../../releases) دانلود کنید.
2. آن را اجرا کنید. نصب به‌صورت per-user در `%LOCALAPPDATA%\xmax` انجام می‌شود (بدون دسترسی ادمین) و WebView2 bootstrapper همراه آن است، پس اگر WebView2 نصب نباشد خودکار نصب می‌شود.
3. **XMAX** را از منوی Start اجرا کنید.
4. **Settings** را باز کنید و کلید API خود را وارد کنید — کلیدهای Anthropic، OpenAI و Gemini ماسک می‌شوند، به‌صورت محلی در `%APPDATA%\com.xmax.app\keys.json` ذخیره می‌شوند، هرگز لاگ نمی‌شوند و بدون ری‌استارت روی اجرای بعدی اعمال می‌شوند. یا فایل `.env` را کنار فایل اجرایی یا در پوشه‌ی کاری قرار دهید (نمونه در `.env.example`).
5. **Settings → Setup**: XMAX هارنس‌های Claude Code و OpenCode را شناسایی می‌کند و نسخه‌شان را نشان می‌دهد. اگر یکی نصب نبود روی **Install** بزنید (دستور رسمی npm اجرا می‌شود؛ Node.js/npm باید در `PATH` باشد).
6. یک پوشه باز کنید، مدل و هارنس را در باکس پرامپت انتخاب کنید و پرامپت بفرستید.

XMAX از CLIهای رسمی Claude Code و OpenCode استفاده می‌کند و خودش آن‌ها را همراه ندارد. Claude Code به کلید Anthropic نیاز دارد؛ OpenCode از اعتبارنامه‌های خودش (`opencode auth login`) استفاده می‌کند.

## ساخت از سورس

پیش‌نیازها: Rust (stable، ابزار MSVC)، Node.js/npm (فقط برای نصب CLI داخل برنامه)، WebView2 runtime (در ویندوز ۱۱ از قبل نصب است) و Tauri CLI نسخه‌ی ۲ برای بسته‌بندی.

```bash
# ساخت برنامه
cargo build --release -p xmax-app

# اجرای تست‌ها و لینت
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# ساخت نصب‌کننده‌ی ویندوز (NSIS، per-user، همراه WebView2 bootstrapper)
cargo install tauri-cli --version "^2"   # یک‌بار
cd crates/xmax-app
cargo tauri build --bundles nsis
```

خروجی‌ها:

- `target/release/xmax-app.exe`
- `target/release/bundle/nsis/xmax_0.1.0_x64-setup.exe`

## مسیرهای تنظیمات و داده‌ها

| مسیر | محتوا |
|---|---|
| `%APPDATA%\com.xmax.app\keys.json` | کلیدهای API ذخیره‌شده در Settings (اولویت بر `.env`) |
| `%APPDATA%\com.xmax.app\preferences.json` | هارنس، مدل، منابع مدل، پوشه‌های اخیر، حالت plan، کلید تأیید |
| `%APPDATA%\com.xmax.app\sessions\` | تاریخچه‌ی جلسه‌ها |
| `%APPDATA%\com.xmax.app\models_cache.json` | کش لیست مدل‌ها |
| `.env` (اختیاری، کنار فایل اجرایی یا پوشه‌ی کاری) | `ANTHROPIC_API_KEY`، `OPENAI_API_KEY`، `GEMINI_API_KEY` — نمونه در `.env.example` |

## امنیت

- کلیدهای API فقط روی همین دستگاه ذخیره می‌شوند، در رابط ماسک می‌شوند، هرگز لاگ نمی‌شوند، به رابط برنمی‌گردند و فقط از طریق محیط به CLI پروایدر انتخاب‌شده داده می‌شوند.
- `.env`، `keys.json` و خروجی بیلد در `.gitignore` هستند.
- دستورها و ویرایش فایل‌ها به‌صورت پیش‌فرض تأیید می‌خواهند؛ کلید تنظیمات این رفتار را کنترل می‌کند.
- چک‌پوینت‌های گیت اجازه می‌دهند تغییرات فایل‌های یک اجرا را با یک کلیک برگردانید.

## ساختار پروژه

| کریت | مسئولیت |
|---|---|
| `crates/xmax-core` | بارگذاری config و `.env`، ذخیره‌گاه محلی کلیدها، ذخیره‌گاه جلسه‌ها، روتر، چک‌پوینت‌های گیت، پیش‌نمایش diff، منشن فایل‌ها |
| `crates/xmax-harness` | trait `Harness`، Claude Code (پروتکل stream-json روی stdin، پرسش‌های `can_use_tool`)، OpenCode (`opencode run --format json`)، شناسایی CLI و دستورهای نصب |
| `crates/xmax-providers` | کاتالوگ مدل‌ها برای Claude، OpenCode، Codex و Antigravity |
| `crates/xmax-app` | برنامه‌ی Tauri v2: دستورها، رویدادها، رابط کاربری (`ui/`)، آیکون‌ها، تنظیمات بسته‌بندی |

## مستندات

`ARCHITECTURE.md`، `DESIGN.md`، `PROJECT.md`، `STRUCTURE.md`، `BUILD-STEPS.md`، `CHECKLIST.md`، `skills/` و موکاپ‌های رابط در `docs/ui/` طراحی و روند ساخت را مستند می‌کنند (این مستندات برنامه‌ریزی به فارسی هستند). اسکرین‌شات‌های واقعی برنامه در `docs/screenshots/` قرار دارند.

## مجوز

MIT — فایل [LICENSE](LICENSE) را ببینید.

</div>
