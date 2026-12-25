# Rhyzen

A web browser written in Rust. Early work in progress; not usable yet.

## Security

See [SECURITY.md](SECURITY.md) for what protects you and what does not.
`RHYZEN_NO_SANDBOX=1` turns the Linux file and program restrictions off.

## Settings

The gear button opens `rhyzen://settings`: display theme (system, light, dark) and
Bionic Reading. Under the dark theme, pages without a dark style of their own are
painted with inverted lightness; images and SVG icons are not changed. Only the
user and Rhyzen's own pages can change settings.

DuckDuckGo searches are sent to its plain HTML results page, because the
script-built one renders blank here.

## Crates

| Crate | Contents | State (2026-12-25) |
|---|---|---|
| `rz-dom` | Arena DOM, `html5ever` tree sink | tests pass |
| `rz-css` | Stylo, Servo `selectors`, `cssparser` | tests pass |
| `rz-net` | Hyper + rustls, cookies, cache, CORS, CSP, WebSocket | tests pass; live HTTPS test not re-run since WebSocket was added |
| `rz-layout` | Own engine: block, floats, inline, flex, grid, table, positioning, stacking | tests pass |
| `rz-js` | Boa bindings and web APIs | tests pass; web APIs partial |
| `rz-store` | redb history, bookmarks, `localStorage` | tests pass |
| `rhyzen` | egui UI, tabs, WebRender painting | tests pass |

Build with `cargo build --release`; for a quick optimised build use
`cargo build --profile fast`. `tools/rustcache` is an optional compiler cache:
`cargo install --path tools/rustcache`, then set `RUSTC_WRAPPER=rustcache`.
For the fastest binary run `tools/pgo/build.sh` (profile-guided, two full builds).

`vendor/boa_engine`, `vendor/boa_ast` and `vendor/boa_gc` are Boa 0.22 with local
changes:

- the collector starts at 32 MiB and runs again when the heap doubles
  (`boa_gc/src/lib.rs`);
- a JIT for numeric functions (`boa_engine/src/vm/jit.rs`);
- a type-predicting JIT for hot loops (`boa_engine/src/vm/baseline.rs`): inline
  number and boolean paths with a guard, and the interpreter's own handlers for
  everything else; `RHYZEN_NO_JIT=1` turns it off;
- `this` is kept for arrows nested inside arrows (`boa_ast/src/scope.rs`);
- `1 ** NaN` is `NaN` (`boa_engine/src/value/operations.rs`).

## Decisions

- **OpenGL, not wgpu.** WebRender renders with OpenGL, so egui uses its `glow`
  backend and both share one context.
- **Stylo 0.25, `selectors` 0.43.** `servo-webgl` 0.9 pins this Stylo version.
- **One thread per tab** for script, style and layout. There is no process
  isolation or sandbox.

## Not implemented

WebGL (`servo-webgl` compiles, but is not wired in), HTTP/3, workers,
IndexedDB, import map `scopes`, multi-column, subgrid, `skew()`, `matrix()` and
3D transforms, conic gradients, `position: sticky`, `text-overflow`, sideways
element scrolling and `scrollTop`, text inside SVG, canvas text and images.
Windows and macOS are untested.

Several web APIs exist only so that scripts do not fail: shadow roots are never
drawn, `Intl` is English only, `Selection` and ranges do little, and observers
report once. Hit testing ignores rotation and scaling.

Animations and transitions move only opacity, `translate()`, `rotate()`,
`scale()`, `color` and `background-color`, and `@keyframes` values cannot use
`var()`. Right-to-left text is reordered one line at a time.

## Speed

No comparison with other browsers has been made. Set `RHYZEN_TIMING=1` to print
the time each load phase takes. Script-heavy pages are slow: GitHub runs its
scripts for several seconds and fills in its file list later still.

The JIT compiles only functions that work on numbers and booleans in local
variables, with no calls, objects or arrays. On two such loops it was 5 and 25
times faster than the interpreter; it does not speed up typical page scripts.
It runs website code as machine code, so a bug in it is a security risk.

With the loop JIT, a release build ran an arithmetic and array loop 49 % faster
and a property loop about 20 % faster; call-heavy, object and DOM tests did not
change. Loops that are mostly function calls stay interpreted. Property reads,
calls and allocation are still done by the interpreter.

Measured on 2026-12-25 with script tests (calls, objects, properties, methods,
DOM): the profile-guided build was 25 to 47 % faster than a plain release build.
The `mimalloc` allocator made object-heavy code about 20 % faster, and the
collector change made DOM work about 35 % faster. The JavaScript in the training
page resembles these tests, so real pages will probably gain less.

## JavaScript goal

Requested: behaviour matching Chrome and Firefox, full web APIs, a JIT in Boa
and no language gaps. **Status: not met.** The JIT is the narrow one above, full
web API parity is not a realistic target, and `test262` has not been run here.

## Next

1. Compare rendering on more sites and add a regression test per flaw fixed.
2. Make script-heavy pages faster; widen the JIT only if measurements justify it.
3. Run `test262` against the vendored Boa.
4. Draw shadow trees, then WebGL.
