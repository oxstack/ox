# Vendored gpui-mobile

This directory is a copy of [gpui-mobile](https://github.com/itsbalamurali/gpui-mobile),
the iOS and Android platform layer for GPUI that OX Mobile runs on.

| | |
| --- | --- |
| Source | https://github.com/itsbalamurali/gpui-mobile |
| Base revision | `5f6afdb570ac2d14f239c8b1e81e483392e9afdd` (upstream HEAD on 2026-12-02) |
| Imported | 2026-12-02 |
| License | Used under **Apache-2.0** (upstream offers `GPL-3.0-or-later OR AGPL-3.0-or-later OR Apache-2.0`). See `LICENSE-APACHE`. |

Left out of the import: `.git`, `.github`, `screenshots` and `example`, except
the four files the OX Mobile Android build uses, kept at their upstream paths:
the framework-only Java hosts `GpuiInputActivity`, `GpuiClipboard` and
`GpuiPathPicker` under `example/android/gradle/app/src/main/java/dev/gpui/mobile/`,
and `example/android/gradle/app/src/main/assets/fonts/NotoColorEmoji.ttf`
(see `app/ox-mobile/build-android.sh`).

## Porting upstream changes

Read the upstream commits since the base revision, port the ones OX needs in a
pull request, then update the base revision above and the list below.

## Local changes

Keep this list current. Each entry names what changed and why.

- `Cargo.toml`: removed `[profile.*]` (workspace members ignore them) and
  `.cargo/config.toml` (`build-android.sh` sets `RUST_FONTCONFIG_DLOPEN=on`).
- `Cargo.toml`: the `gpui-pre` dev-dependency with `test-support` became the
  opt-in feature `gpui-tests`, and `fling_guard`'s one GPUI-context test is
  behind it. Otherwise `cargo test --workspace` would turn on GPUI's
  test-support for the whole workspace.
