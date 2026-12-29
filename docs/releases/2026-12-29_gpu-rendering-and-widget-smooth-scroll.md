# Release: GPU rendering + widget-level smooth scrolling (v0.3.1)

**Date:** 2026-12-29
**Branch:** `main`
**Pre-merge base SHA:** `000239b` (rollback target)
**Release tag:** `v0.3.1`

## Summary

Fixes slow, laggy scrolling when viewing markdown documents by enabling GPU-accelerated rendering (`wgpu`, with automatic `tiny-skia` CPU fallback) and moving wheel smooth-scrolling out of the `App::update` / `App::view` cycle into a widget-level wrapper. Scrolling now runs with zero `App::view()` calls, zero full-document re-layouts, and snappy frame-rate-independent easing across 60/120/144/240Hz displays.

## Scope

**Files Created**
- `docs/releases/2026-12-29_gpu-rendering-and-widget-smooth-scroll.md` (this doc)

**Files Modified**
- `Cargo.toml` — added `"wgpu"` to `libcosmic` features; bumped crate version `0.3.0` → `0.3.1`
- `Cargo.lock` — synced `galaxy-md` version to `0.3.1` and added `iced_wgpu` under `libcosmic`
- `src/main.rs` — replaced app-level `mouse_area` overlay + `window::frames()` easing loop (`Message::Wheel`, `Message::AnimateScroll`) with widget-level `SmoothScroll` + O(1) `ScrollStep` `Operation`, time-based exponential easing, and 5 unit tests

## Behavioral Impact

Explicit behavior changes (all intended):
- **GPU rendering:** `iced_renderer` now uses `fallback::Renderer<iced_wgpu::Renderer, iced_tiny_skia::Renderer>` instead of CPU-only `iced_tiny_skia::Renderer` (`Cargo.toml:21-25`). Automatically falls back to `tiny-skia` if no compatible GPU adapter is available.
- **Zero-rebuild scrolling:** Wheel easing and trackpad scrolling no longer publish `App::Message`s (`src/main.rs:125-315`), eliminating per-frame `App::view()`, `render_sections()`, full-document layout, and O(N) widget-tree `scroll_by` walks.
- **Snappier wheel feel:** Switched from per-frame `0.18` decay (`60px`/line, ~22 frames / 370ms+ at 60Hz) to frame-rate-independent exponential decay (`SCROLL_STEP = 80.0`, `30%` immediate first-frame impulse, `SCROLL_DECAY_RATE = 24.0`, ~135ms settle), instant reset on direction reversal, and immediate termination at scroll boundaries (`src/main.rs:30-118`).
- **Trackpad & code blocks:** `ScrollDelta::Pixels`, horizontal wheel deltas, and `Shift+wheel` pass straight through to `scrollable` natively.

## Test Plan

- `cargo test --offline` — 13 unit tests passed (8 existing `markdown_to_plain_text` tests + 5 new scrolling tests covering frame-rate independence, snappy convergence to zero, zero-`dt` safety, up/down symmetry, and instant reversal).
- `cargo clippy --all-targets --offline -- -D warnings` — clean.
- `cargo build --release --offline` — built cleanly; confirmed `iced_wgpu::window::compositor` and `SmoothScroll` symbols in `target/release/galaxy-md`, with no new dynamic link dependencies (`ldd`: `libc`, `libm`, `libgcc_s`).
- Manual runtime verification on COSMIC Wayland desktop confirming snappy scrolling performance and clean stderr.

## Docs Updated

- `docs/releases/2026-12-29_gpu-rendering-and-widget-smooth-scroll.md` created.
- `README.md` unchanged — existing feature list ("Smooth mouse-wheel scrolling") and apt dependencies remain accurate.

## Rollback Plan

To revert this release back to `000239b`:

```bash
git revert <release-commit-sha>
```

And reinstall via `just install`.

## Open Questions / Decisions

- **Resolved:** The `v0.3.0` app-level overlay + `window::frames()` approach triggered a full `UserInterface` rebuild and layout on every animation frame while running on CPU-only `tiny-skia`. Moving easing into a `Widget` wrapper with an O(1) `Operation` + enabling `wgpu` resolves both bottlenecks without any upstream `libcosmic` fork.
- No decision-log entries required — no eligibility, money, rounding, authorization, or event-timing business logic touched.
