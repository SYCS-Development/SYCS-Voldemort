# Third-party notices

The original source code, documentation, configuration, and assets in this
repository are licensed under the MIT License in [LICENSE](LICENSE), except
where a file says otherwise or is listed below. Third-party works retain their
own copyright notices and licenses; they are not relicensed under MIT.

## Files included in this repository

| Files | Upstream project and version | License | License text |
| --- | --- | --- | --- |
| `webapp/static/vendor/bootstrap/` | Bootstrap 5.3.3 | MIT | [LICENSES/Bootstrap-MIT.txt](LICENSES/Bootstrap-MIT.txt) |
| `webapp/static/vendor/bootstrap-icons/` | Bootstrap Icons 1.11.3 | MIT | [LICENSES/Bootstrap-Icons-MIT.txt](LICENSES/Bootstrap-Icons-MIT.txt) |
| `webapp/static/vendor/lightweight-charts/` | TradingView Lightweight Charts 5.2.1 | Apache-2.0 | [LICENSES/Apache-2.0.txt](LICENSES/Apache-2.0.txt) |
| `webapp_admin/static/icons/sprite.svg` | Bootstrap Icons 1.13.1 (only the icons the admin UI uses, extracted by `tools/build_icon_sprite.py`) | MIT | [LICENSES/Bootstrap-Icons-MIT.txt](LICENSES/Bootstrap-Icons-MIT.txt) |
| `assets/jp_prefectures.json`, `rust/apps/bot/assets/jp_prefectures.json` | Global Map Japan version 2.1, administrative boundaries (`polbnda_jpn`), Geospatial Information Authority of Japan; simplified by `tools/build_pref_polygons.py` | Public Data License (Version 1.0) | <https://www.gsi.go.jp/kankyochiri/gm_jpn.html> |

The corresponding minified files also retain their upstream headers. No
separate upstream `NOTICE` file is included in this repository.

The prefecture outlines are a modified work: the source data was simplified and
merged into one file. The earthquake map the bot draws carries the attribution
the license asks for ("地理院タイル・地球地図日本（国土地理院）を加工して作成").

## Runtime and build dependencies

The applications (the Discord bot, the admin UI, the web API, and the
DJAudio CDN) are written in Rust under `rust/`. The crates listed in
`rust/Cargo.lock` are compiled into their binaries. Those crates are not
relicensed by this repository; each keeps its own license, which applies when
a built binary or container image is redistributed.

The container images that production uses also contain software installed
while the images are built. What is installed is defined in
`docker/*.Dockerfile`, `docker/nginx/Dockerfile`, and `docker-compose.yml`:

| Image or service | Upstream software it contains |
| --- | --- |
| Bot (`docker/bot-rs.Dockerfile`) | the `debian:bookworm-slim` base image; the Debian packages `ca-certificates`, `tzdata`, `fonts-noto-cjk`, `libopus0`, and `ffmpeg`; the `yt-dlp_linux` executable, downloaded from the latest yt-dlp GitHub release at build time; the `deno` executable, copied from the `denoland/deno:bin` image |
| Admin UI, web API, CDN (`docker/admin-rs.Dockerfile`, `docker/web-rs.Dockerfile`, `docker/cdn-rs.Dockerfile`) | the `debian:bookworm-slim` base image; the Debian packages `ca-certificates` and `tzdata` |
| nginx (`docker/nginx/Dockerfile`) | the official `nginx:1.28.0-alpine` image |
| Backup (`docker/postgres-backup.Dockerfile`) | the official `postgres:16-alpine` image |
| Other services in `docker-compose.yml` | the official `postgres:16-alpine`, `valkey/valkey:8-alpine`, and `alpine:3.21` images, used as they are |

Some software is used only while building and is not in the final images:
the `rust:1.100.0-slim-bookworm` image (with `pkg-config`, `cmake`, and
`libopus-dev` for the bot), the `python:3.13-slim` image with the CSS and
JavaScript minifiers `rcssmin` and `rjsmin` (for the admin UI and nginx
images), and QEMU (`qemu-user`, or `qemu-x86_64` for nginx) in the stages
that check the binaries start on the production CPU.

Each of these keeps its own license. Before distributing a built image or
executable, generate and review a dependency notice/SBOM for the exact
installed versions.

## Code that follows other projects

To give exactly the same results as the Python programs they replaced, some
Rust modules follow the source code of other projects closely. The
documentation at the top of each module names the code it follows. The main
ones are:

| Rust files | Upstream code named in the file |
| --- | --- |
| `rust/crates/sycs-imaging/` | Pillow 13.0.0 (`libImaging` and `ImageDraw`). `src/lib.rs` keeps Pillow's copyright and license notice. |
| `rust/crates/sycs-text/` | Pillow 13.0.0 (`_imagingft.c`) and the FreeType 2.14.3 smooth rasterizer (`src/smooth/ftgrays.c`, in `src/ftgrays.rs`) |
| `rust/apps/bot/src/earthquake_map/geo.rs` | `asinh` and `log1p` from glibc 2.41, originally fdlibm. The file keeps the original Sun Microsystems notice. |
| `rust/apps/bot/src/djaudio_meta/id3.rs` and `rust/apps/bot/src/djaudio_meta/id3/` | mutagen 1.48.1 (reading and writing ID3 tags) |
| `rust/apps/bot/src/colorthief.rs` | colorthief 0.2.1 |
| `rust/apps/bot/src/djaudio_meta/difflib.rs` | `difflib.SequenceMatcher` from Python 3.13 |

Other modules reproduce the behaviour of the Python standard library and of
Python packages (for example starlette, itsdangerous, psutil, APScheduler,
and pywebpush); their documentation says which.

The license obligations of these modules have not been reviewed. In
particular, the previous version of this file noted that mutagen is a
GPL-2.0-or-later dependency. The bot no longer installs mutagen, but
`djaudio_meta/id3` follows its code. This repository is public, and the images
built from it are published to GHCR, so the question is not only one for
future redistribution: confirm the applicable obligations for the source in
this repository and for the published bot image.
