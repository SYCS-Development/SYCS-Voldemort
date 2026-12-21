# SYCS Voldemort

A Discord bot that takes care of running a server, plus a web panel to manage it.

Metal spot prices, AI chat, audit logging, join and leave records, earthquake alerts,
music playback, text-to-speech — all of it in one bot.

Settings can be changed **either from Discord slash commands or from a browser-based
admin panel**. Which features are reachable from which is tabulated in
[docs/FEATURES.ja.md](docs/FEATURES.ja.md).

日本語版: [README.ja.md](README.ja.md)

## What is in it

- Precious metal prices (gold, silver, platinum)
- AI conversation, restricted to channels you nominate
- Audit logging and long-term retention of user state
- Join/leave greetings and voice-channel notifications
- Sticky messages and reaction roles
- Google News delivery and earthquake alerts (P2PQuake)
- Music download and playback (DJAudio-DL)
- Text-to-speech, with per-user voice settings and a pronunciation dictionary
- Detection of suspicious activity
- An admin panel and a web tracker for metal prices

## Processes

Everything is written in Rust (`rust/`). CI builds the images and pushes them to GHCR; production's
`docker-compose.yml` only pulls them (nothing is built on the server). The former Python apps
(`main.py`, `admin_main.py`, `web_main.py`) were removed on 2026-11-30.

| Process | Where | Role |
|---|---|---|
| Discord Bot | `rust/apps/bot` | Discord events and slash commands |
| Admin panel | `rust/apps/admin` | Management panel |
| Web | `rust/apps/web` | Metal price tracker API |
| Delivery | `rust/apps/cdn` | DJAudio-DL downloads (`/dlaudio/`) |
| nginx | `docker/nginx` | The only way in. Serves the static files and the web app shell (`index.html`, `sw.js`) |

The Rust code is described in [rust/README.ja.md](rust/README.ja.md) (Japanese).

## Running it

Production runs on Docker Compose (`docker-compose.yml`). The environment-variable reference is in
[docs/SETUP.ja.md](docs/SETUP.ja.md); upgrading, checking and rolling back are in
[docs/UPGRADE.ja.md](docs/UPGRADE.ja.md).

## Checks during development

Tests, builds, formatting and mutation tests all run on GitHub Actions (every push to `main` and every
pull request; the entry point is `.github/workflows/ci.yml`). The whole pipeline is described in
[docs/CI.ja.md](docs/CI.ja.md) (Japanese).

---

## Documentation

| | |
|---|---|
| [docs/DESIGN.ja.md](docs/DESIGN.ja.md) | Overall design: how it is built and why |
| [docs/FEATURES.ja.md](docs/FEATURES.ja.md) | Every feature in detail, and which of them can be driven from where |
| [docs/COMMANDS.ja.md](docs/COMMANDS.ja.md) | Slash command reference |
| [docs/SETUP.ja.md](docs/SETUP.ja.md) | Docker Compose, environment variables, multi-instance setups |
| [docs/ADMIN.ja.md](docs/ADMIN.ja.md) | Using the admin panel, where data is stored |
| [docs/BACKUP.ja.md](docs/BACKUP.ja.md) | What is and is not protected, how to restore, restore rehearsal |
| [docs/UPGRADE.ja.md](docs/UPGRADE.ja.md) | Upgrading production: which version is running, what changes, what to check afterwards, how to roll back |
| [docs/MONITORING.ja.md](docs/MONITORING.ja.md) | What Netdata can see, which alarms to set, what to check when it cannot read. What is sent to the public status page (Statuspage) |
| [docs/TROUBLESHOOTING.ja.md](docs/TROUBLESHOOTING.ja.md) | Common problems, directory overview |
| [Wiki](https://github.com/SYCS-Development/SYCS-Voldemort/wiki) | Finished plans and records of past production upgrades |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to work on this repository (summary; full guide in Japanese) |

Detailed documentation is Japanese-only for now.

## License

The original code and documentation in this repository are licensed under the
[MIT License](LICENSE). Copyright (c) 2026 Hibiki Suzuki.

This repository also includes third-party assets and uses third-party runtime
dependencies under their respective licenses. See
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) before redistributing a built
image or executable.
