# Spare: working conventions

One Windows program that keeps a spare copy of a desktop's files on a laptop, and on a USB drive if one is chosen (`drive.rs`). Made for the owner's father, who does not want complexity. README.md says what it does; `src/lib.rs` maps the code.

## What the owner wants

- **Super easy.** One thing asked at a time, large text, plain words, one main button a page. Before adding a setting, find a way not to need it.
- **One `.exe`**, nothing else to install. It moves itself to `%LOCALAPPDATA%\Programs\Spare` when set up.
- **Isobar's look** (chart paper, Barlow, violet), with bigger text and always light. Green, amber and red mean how things stand and nothing else.
- Once set up, it runs by itself.

## Hard rules

- **Losing a file is the worst outcome.** The laptop never overwrites or deletes outright: things move to `Spare kept files`. When unsure, keep both, wait, or stop and ask.
- **The desktop only changes when someone at it says so.** Backups go one way. Files come back (`bring.rs`) after a yes on the desktop, never by themselves, and what they replace is kept. What to offer is worked out from the laptop's record of what was sent, never from which file is newer.
- **The USB drive follows the same rules,** through the same `vault`. Only a drive someone chose is written to, only in its `Spare backup` folder, and it may be pulled out at any moment.
- **No backup while restoring.** An empty new desktop must never look like "everything was deleted".
- **Never take "can't see it" for "deleted".** A missing or unreadable folder stops deletions under it.
- **No Windows shares, passwords or accounts, and no internet.** Pairing is the code (SPAKE2), then the two computers' own keys (Noise IK).
- **Paths from the network are checked** (`vault::check`) before they touch the disk.
- Saved settings use `#[serde(default)]`: add fields, never rename one. A changed message needs a new `proto::VERSION`; old and new then tell the person to update.

## Checks before pushing

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --target x86_64-pc-windows-gnu -- -D warnings
cargo test
```

For anything visible, run it and look: two copies under Xvfb with `SPARE_HOME`, and the `.exe` under Wine (start Wine with a bare environment, `env -i ... LC_ALL=C.UTF-8`; with the session's own it crashes, and without the language accented names go wrong). The Windows build of the tests runs under Wine too. Wine's `netsh` does nothing, so the firewall step can only be tested on Windows.

## User manual

`docs/manual/index.html`, printed with `node docs/manual-pdf.cjs out.pdf`. It's for the owner's father: large print, one job a page, no computer words he wouldn't use; the last part is for whoever helps him. **Keep it current:** a change to a screen, a time limit or a file's place updates it in the same commit, with fresh pictures (the `.exe` under Wine, `LogPixels` 192, user name `Dad`). Look at every page after printing: nothing spilling, no button cut through.

## Not verified yet

On real Windows: the firewall permission, start-up after a reboot, the tray icon's look, SmartScreen, OneDrive's online-only files, a real USB drive (being found, especially a large USB disk; pulled out part way; ejecting; speed with many small files), files locked by programs, and a first backup of real size over Wi-Fi.
