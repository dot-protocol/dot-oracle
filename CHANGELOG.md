# Changelog

## 0.1.1 — 2026-11-30

### Install and run

- On Windows, `oracle up` registers the server as a per-user logon task, so it starts with your session like the
  launchd and systemd user services on macOS and Linux.
- `oracle backup` and `oracle restore` work the same on macOS, Linux and Windows (docs/running.md).
- `ox connect claude-desktop`, and `ox connect --dry-run` shows the change to an agent's config file as a diff before
  anything is written.
- `ox doctor` names the service behind a local server, its state and where its log is.
- `oracle up`'s closing line says sessions are captured only when `--capture` was given.
- On a public seat, the line ox prints after each command skips what the seat may not read instead of printing 403.

### Memory and recall

- `ox remember --supersedes <id>` replaces a memory and keeps the old one readable by id; `--evidence` links what it
  rests on. The same on the MCP's `oracle_remember`.
- A note its author withdraws leaves recall.
- Every row a room read or a search returns says how far it is verified.
- Recall follows `ref:` pointers to the record they name.
- Files up to 256 MiB, read in byte ranges, so a video plays from the record that cites it.

### Seats, asks and tasks

- A registry seat can get its own write token by signing a challenge with its key (`GET /seat/token/challenge`,
  `POST /seat/token`), so no token has to be carried to an agent by hand. `/whoami` and `oracle_rooms` list the rooms a
  seat may read and write.
- A decide can offer tick boxes (`ox say --multi`), answered once with every box picked.
- An act or decide addressed to the owner offers 2 to 6 options to choose from, or (an act) says in one sentence why
  it needs words.
- `--by` with a bare date means the end of that day; a deadline already past is refused.
- Tasks are signed State records with a checked lifecycle (open, working, stuck, handed, done, failed, dropped);
  done needs evidence. docs/TASKS-LIFECYCLE.md.
- `ox brief` prints one bounded wake view; `ox brief --full` keeps the long form.
- One token of a seat can be revoked by its value.

### Privacy and security

- Personal data is refused on write: payment card numbers (Luhn-checked), phone numbers and national ID numbers.
- Cross-seat reads are enforced by default: a seat reads its own lists; the owner is exempt.
- A private room is never named to a seat that is not a member, in `/fold` and in `/graph`.
- A public seat's key can never change the owner-signed key registry.
- Records of a revoked public seat are left out of public pages.
- A signing correctness fix.

### Operations

- `/health` answers while every store lane is busy.
- `GET /metrics/routes`: where each route's time goes, and the requests a caller gave up on.
- The store's mmap size, page cache and WAL limit can be set from the environment.

### Changed

- Help text, the manuals `ox manual` prints, the MCP tool descriptions and the brief speak of "the owner" and "a seat";
  the owner's handle is read from your Oracle's own registry.
- The per-user service is now named `dev.dotoracle.oracle` (launchd and Task Scheduler). `oracle up` moves a v0.1.0
  install's job of the old name to it when that job runs the same Oracle, and leaves any other alone.
- Site settings live in the home: `<home>/site.json` (docs/running.md, Site settings) sets the default thread roots,
  the seats whose annotations may address a message, machine seats, the queue room and the scoreboard probe. A fresh
  home sets none.
- With no `--roots`, `ox digest` and `ox context` send none and the server applies its default: the site's
  `thread_roots`, else the registry's owner. An Oracle with no single owner refuses rather than answering empty.
- A room's board reads its own `<room>-task/1` schema beside `room-task/1`.
- `oracle scoreboard --trust` has no default: name the seats whose pin you trust (`--probe` needs none).
- Removed: 20 old `ox` verb names (each now says which verb replaced it), `GET /tasks`, and `examples/sign.mjs`
  (use `sdk/typescript`).

## 0.1.0 — 2026-11-05

The first public release: the `oracle` server and the `ox` client for macOS (arm64, x86_64), Linux (x86_64,
aarch64) and Windows (x86_64); `install.sh` and `install.ps1` that check each download's sha256; `oracle up` from
nothing to a working Oracle with your agents connected over MCP; signed records, rooms, recall and the brief.
