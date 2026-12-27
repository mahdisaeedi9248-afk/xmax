# اسکیل: Async و اجرای CLI

## کی استفاده شود

هر وقت یک CLI خارجی (Claude Code، OpenCode و…) را از کد راست اجرا می‌کنی و خروجی‌اش را زنده می‌خوانی. قلب مراحل ۲ و ۵.

## قانون‌ها

1. فقط `tokio::process::Command`؛ هرگز `std::process::Command` برای کار طولانی، چون ترد را قفل می‌کند.
2. stdout و stderr هر دو `piped` باشند. stderr را جدا بخوان و به‌عنوان خطا/لاگ گزارش کن؛ هرگز بی‌صدا دور نینداز.
3. خروجی خط‌به‌خط خوانده می‌شود (`BufReader` + `lines()`)، چون خروجی ایجنت‌ها NDJSON است: هر خط یک رویداد کامل.
4. برای هر اجرا timeout بگذار. ایجنتی که گیر کرده نباید برنامه را برای همیشه نگه دارد.
5. کاربر باید بتواند اجرای در حال انجام را متوقف کند؛ هندل پروسه نگه داشته می‌شود تا `kill` ممکن باشد.
6. آرگومان‌ها جدا جدا به `arg()` داده می‌شوند. هرگز دستور را به‌صورت یک رشته‌ی شل نساز (خطر تزریق و به‌هم‌ریختن کوتیشن).
7. خطاها با `thiserror` تایپ‌دارند؛ `unwrap()` در مسیر اجرای CLI ممنوع.

## مثال

```rust
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use std::process::Stdio;
use std::time::Duration;

let mut child = Command::new("claude")
    .args(["-p", prompt, "--output-format", "stream-json", "--verbose"])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;

let stdout = child.stdout.take().expect("stdout piped");
let mut lines = BufReader::new(stdout).lines();

let run = async {
    while let Some(line) = lines.next_line().await? {
        // هر خط یک رویداد JSON است؛ پارس و ارسال به رابط
        let event: serde_json::Value = serde_json::from_str(&line)?;
        on_event(event);
    }
    child.wait().await
};

match tokio::time::timeout(Duration::from_secs(600), run).await {
    Ok(result) => result?,
    Err(_) => { /* timeout: پروسه را بکش و به کاربر بگو */ }
}
```

روی ویندوز برای جلوگیری از پنجره‌ی کنسول سیاه:

```rust
#[cfg(windows)]
{
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}
```

## دام‌های رایج

- **خواندن نکردن stderr = بن‌بست.** اگر بافر stderr پر شود و کسی نخواند، پروسه‌ی فرزند قفل می‌کند و برنامه هنگ می‌کند. هر دو استریم را هم‌زمان بخوان (مثلاً با `tokio::spawn` جدا برای stderr).
- خط JSON ممکن است خیلی بلند باشد؛ بافر پیش‌فرض `lines()` را دست نزن ولی خط ناقص آخر را خطا حساب نکن.
- اسم باینری روی ویندوز ممکن است `claude.cmd` یا `opencode.cmd` باشد. اگر `spawn` خطای «پیدا نشد» داد، اول با `where claude` در ترمینال چک کن و پیام خطای واضح به کاربر بده، نه کرش.
- timeout بدون kill یعنی پروسه‌ی یتیم روی سیستم می‌ماند. همیشه بعد از timeout پروسه را بکش.
- خروجی را جمع نکن تا آخر کار نشان بدهی؛ کاربر باید استریم زنده ببیند.
