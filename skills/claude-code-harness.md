# اسکیل: هارنس Claude Code

## کی استفاده شود

پیاده‌سازی و نگهداری `crates/xmax-harness/src/claude_code.rs` — هارنس اصلی برنامه. مرحله‌ی ۲ و هر تغییری در رفتار اجرای Claude Code.

## قانون‌ها

1. Claude Code هارنس اصلی است. هیچ مسیری در کد نباید هارنس دیگری را پیش‌فرض کند.
2. اجرا فقط headless است: `claude -p` با خروجی `stream-json`. حالت تعاملی (TUI) هرگز از داخل برنامه باز نمی‌شود.
3. هر خط stdout یک رویداد JSON است. رویداد اول `system/init` است و رویداد آخر `result` با متن نهایی و هزینه. رویداد ناشناخته کرش نمی‌کند؛ لاگ و رد می‌شود.
4. مدل انتخابی کاربر با `--model <name>` پاس داده می‌شود. اگر کاربر مدلی انتخاب نکرده، فلگ را نفرست تا پیش‌فرض خود Claude Code اعمال شود.
5. در حالت `-p` پرامپت مجوز تعاملی وجود ندارد؛ ابزاری که نیازمند تأیید باشد رد می‌شود. رد شدن باید در رابط به کاربر نشان داده شود، نه پنهان. ابزارهای امن را می‌توان با `--allowedTools` پیش‌تأیید کرد؛ فهرستش را کاربر در تنظیمات تعیین می‌کند، نه کد به‌صورت پنهانی.
6. سقف دورها با `--max-turns` قابل تنظیم است تا اجرای بی‌پایان نداشته باشیم.

## مثال

```powershell
claude -p "run the tests and fix failures" --output-format stream-json --verbose --include-partial-messages
claude -p "explain this file" --model claude-sonnet-4.5 --output-format stream-json --verbose
```

پارس رویداد در راست (ساده و مقاوم):

```rust
let event: serde_json::Value = serde_json::from_str(&line)?;
match event["type"].as_str() {
    Some("system") => { /* init: مدل و ابزارها */ }
    Some("assistant") => { /* تکه‌های متن پاسخ؛ به رابط بفرست */ }
    Some("result") => { /* متن نهایی + هزینه؛ پایان اجرا */ }
    _ => { tracing::debug!("unknown claude event: {line}"); }
}
```

## دام‌های رایج

- `--output-format stream-json` بدون `--verbose` کامل کار نمی‌کند؛ هر دو را با هم بفرست. برای متن توکن‌به‌توکن `--include-partial-messages` هم لازم است.
- کل خروجی یک JSON واحد نیست؛ هر خط جداگانه پارس می‌شود. `serde_json::from_str` روی کل stdout خطا می‌دهد.
- اگر `claude` روی PATH نباشد، spawn خطا می‌دهد. پیام واضح نشان بده: «Claude Code پیدا نشد» و راه نصب را بگو، نه خطای خام سیستم‌عامل.
- هزینه‌ی داخل رویداد `result` تخمینی است؛ در رابط با برچسب تقریبی نشانش بده.
- پرامپت کاربر را هرگز داخل رشته‌ی شل نچسبان؛ آرگومان جدا به `arg()` بده (اسکیل async-cli).
