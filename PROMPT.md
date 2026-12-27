# پرامپت شروع برای مدل سازنده

این متن را همراه این پکیج به مدل بده:

```
Read PROJECT.md, STRUCTURE.md, SKILLS.md and BUILD-STEPS.md fully
before writing any code. Look at the UI mockups in docs/ui/.

Build the XMAX desktop app in Rust with Tauri v2, following the
exact folder structure in STRUCTURE.md and the build order in
BUILD-STEPS.md.

Rules:
- Main harness is Claude Code; other tools only provide models.
- User can switch between Claude Code and OpenCode harnesses.
- Model selection lives only inside the prompt box, grouped by provider.
- Sidebar is navigation only: sessions and projects, no agent list.
- UI must match the reference mockups: warm near-black terminal
  style, monospace, sharp corners, minimal.
- API keys only from .env, never in code.
- Use the exact headless CLI flags documented in SKILLS.md.

Work one build step at a time. After each step, run it, verify it
works, and report before continuing to the next step.
```
