# Third-Party Licenses & Attributions

This unofficial modified fork of Smooth is distributed under the **GNU General Public License v3.0 (GPL-3.0-only)** — see [`LICENSE`](LICENSE) for the full license text.

In addition to upstream [`fursonek/smooth`](https://github.com/fursonek/smooth) (GPL-3.0-only), this modification incorporates and adapts code, optical constants, and HLSL shaders from the following MIT-licensed open-source projects (MIT is GPL-3.0 compatible; full copyright and permission notices are preserved below as required by the MIT License):

---

## 1. RustyFiles (`gelenmedya/rustyfiles`)

- **Repository**: https://github.com/gelenmedya/rustyfiles
- **License**: MIT License
- **Used in**:
  - `crates/compose/src/glass.hlsl` (adapted from `crates/rf-glass/src/glass.hlsl`)
  - `crates/compose/src/hyperglass.rs` (`Look::regular`, `Look::sized`, `Cb`, `glass_washes`, 9-level Jimenez blur pyramid & DXGI capture pipeline adapted from `crates/rf-glass/src/gpu.rs`, `crates/rf-glass/src/lib.rs`, `crates/rf-glass/src/capture.rs`, and `crates/rf-app/src/theme.rs`)
  - Glass & Transparency settings layout/presets (`Mica`, `Mica Alt`, `Acrylic`, `Solid`, `HyperGlass`, and optical sliders)

```text
MIT License

Copyright (c) 2026 Özer Güzel (gelenmedya)

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

---

## 2. amazing-glass (`tomacco/amazing-glass`)

- **Repository**: https://github.com/tomacco/amazing-glass
- **License**: MIT License
- **Used in**:
  - Optical refraction model & presets referenced in `crates/compose/src/glass.hlsl`

```text
MIT License

Copyright (c) 2026 Ivan Tomac

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
