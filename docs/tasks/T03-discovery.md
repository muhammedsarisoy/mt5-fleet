# T03: Terminal discovery + multi-install guide

**Agent:** Codex · **Files:** `crates/fleet-bridge/src/discovery.rs`, `docs/MULTI-TERMINAL.md`

## Code
`pub fn discover_terminals() -> Vec<TerminalRef>`
* Scan `%APPDATA%\MetaQuotes\Terminal\*\origin.txt`. It is UTF-16LE with a BOM, or ANSI; handle both. It contains
  the install directory. Use the entry if `<dir>\terminal64.exe` exists. Label = install folder name.
* Also scan `C:\Program Files\*\terminal64.exe` and `C:\Program Files (x86)\*\terminal64.exe`, one level deep.
* De-duplicate by `account_key`. Sort by label.
* Portable installs cannot be discovered; the UI offers "Add terminal..." with a file picker (T04).
* Pure parsing in a testable function, `parse_origin(bytes) -> Option<String>`, with unit tests for UTF-16 BOM,
  UTF-8 and garbage input.

## Doc: `docs/MULTI-TERMINAL.md`
A step-by-step user guide (English, plus a short Turkish summary at the end):
1. Why one install per account.
2. Install a second, third or fourth copy: run the broker installer again and choose a different folder, **or** copy
   an existing install folder to `C:\MT5\Acc2\`.
3. Portable mode (`/portable`): data stays inside the install folder. Recommended for copies. How to make a
   shortcut with the flag.
4. Log each terminal into its account once. Enable **Algo Trading** (needed for API orders). Keep "Save password"
   ticked so a terminal restart logs back in.
5. RAM/CPU note: each terminal uses about 150-300 MB. Close unused charts.
6. Prop-firm note: some firms restrict copy trading, EAs or identical trades across accounts. Users must check
   their firm's rules. This tool does not decide that for them.
