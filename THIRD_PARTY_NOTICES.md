# Third-party assets

File-type glyphs in `assets/file-icons/` are from
[Lucide](https://github.com/lucide-icons/lucide), fetched from its default branch.
SVGs are unmodified. Their full ISC/MIT notices are retained in
[assets/file-icons/LICENSE](assets/file-icons/LICENSE).

Zed also acknowledges Lucide in its icon notices; no Zed application code is copied.
The application code remains Apache-2.0.

## Vello Hybrid adapter

`vendor/anyrender_vello_hybrid` contains the Cargo manifest and Rust sources of
[anyrender_vello_hybrid 0.11.0](https://crates.io/crates/anyrender_vello_hybrid/0.11.0)
from Dioxus Labs, used under the Apache License 2.0 in LICENSE.
The upstream crate archive has SHA-256
`b5139465733e457ebd2dd04efbee5aa6fbc1d8747d0e3fe0f81b8de4f240cb01`.

Roxidian enables the experimental glyph atlas for untransformed fills
in `src/scene.rs` and uses
nonblocking device polling after presentation in `src/window_renderer.rs`.
When updating the renderer, check that Cargo still selects the patch or that
the upstream adapter handles both operations. Remove the patch once upstream
provides equivalent behavior.
