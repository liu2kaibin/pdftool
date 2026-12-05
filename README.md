# pdftool

Local-first PDF toolkit: a modular Rust library (`pdf-core`), a command-line interface
(`pdf-cli` / `pdftool`), and a desktop workbench window built with Tauri 2.

The layout follows the classic desktop PDF reader pattern: a tab bar on top (开始 / 批注 / 页面 /
表单 / 安全 / 转换 / 编辑), the action list on the left, the page canvas in the middle, and the
parameter panel on the right. Every action reads the current PDF and writes a **new file** — the
original is never modified.

Everything runs locally. No cloud services, no accounts, no telemetry.

## Features

- **View & inspect** — page canvas (PDF.js rendering), metadata / security / bookmark inspection,
  text search, image listing.
- **Edit** — replace text, delete region text (true content-stream removal, bytes are gone from
  the file), restyle text (size / color / fake bold) and vector paths (stroke / fill / width),
  translate paths, swap fonts (standard-14 or embedded CJK subset), image replacement and
  opacity.
- **Annotate** — highlight / underline / strikeout / squiggly, sticky notes, shapes, ink,
  redactions (paint-over, or deep removal of the underlying text), annotation list panel.
- **Organize pages** — rotate, delete, extract, reorder, reverse, crop, resize, n-up, merge,
  split, bookmarks.
- **Decorate** — text watermarks (add / list / update / remove), headers & footers, backgrounds,
  attachments.
- **Forms & security** — AcroForm inspect / fill / flatten, encrypt / decrypt / permissions,
  sanitize.
- **Convert** — text extraction, text / images to PDF, PDF to PNG images, document comparison
  with a structured diff panel.
- **Extras** — export the current page as PNG, print the document, dark theme.

## Repository layout

| Path | Contents |
|---|---|
| `crates/pdf-core` | The library: parsing, content-stream editing engine, fonts (CJK subsetting), annotations, watermark management, conversion, comparison. |
| `crates/pdf-cli` | The `pdftool` command-line interface covering the full library surface. |
| `apps/desktop` | The Tauri 2 window (React + TypeScript front end, Rust `run_operation` IPC seam). |

## Building

Requirements: Rust (stable, edition 2024), Node.js 18+, and for the desktop window a working
Tauri 2 toolchain (see [tauri prerequisites](https://tauri.app/start/prerequisites/)).

```bash
# Library + CLI
cargo build --release -p pdf-cli

# Desktop window (dev build, no installer bundle)
cd apps/desktop
npm install
npx tauri build --debug --no-bundle
# → target/debug/pdftool-desktop.exe
```

## Tests

```bash
cargo test --workspace            # library + CLI + desktop IPC tests
cd apps/desktop && npm test       # front-end parameter assembly tests
cargo run -p pdf-cli --example make_fixtures -- demo_out   # regenerate binary fixtures
```

The desktop integration tests read binary fixtures from `demo_out/` (gitignored). Regenerate
them with the `make_fixtures` example shown above before running `cargo test -p pdftool-desktop`.

## Command-line examples

```bash
pdftool inspect doc.pdf --json
pdftool watermark remove in.pdf -o out.pdf --pages 1-3
pdftool replace-text in.pdf -o out.pdf --find "Acme" --replace "Client" --pages ""
pdftool edit delete-region in.pdf -o out.pdf --page 1 --rect "72,700,300,740"
pdftool edit font-swap in.pdf -o out.pdf --page 1 --rect "72,700,300,740" --font helvetica-bold
pdftool images set-opacity in.pdf -o out.pdf --page 1 --name Im1 --opacity 0.4
pdftool security encrypt in.pdf -o out.pdf --user-password secret --owner-password master
```

Run `pdftool --help` for the full command surface.

## License

MIT — see [LICENSE](LICENSE).

## Known limitations

- Text deletion / font swap work at the operator level with line-origin granularity: `TJ` arrays
  are handled as whole operators, and no font metrics are tracked, so re-written runs may have
  slightly different advance widths (line origins are preserved).
- Watermark management recognizes watermarks added by pdftool itself (they carry a
  `GS_WM` ExtGState marker); third-party watermarks are not detected.
- Redaction "paint-over" mode keeps the underlying bytes by design; use the `removeContent`
  (deep) mode when the bytes must be truly destroyed.
- Colors are handled in `rg`/`RG` (RGB) space; `sc`/`scn`-colored content falls back to injected
  overrides.
- Rotated pages (`/Rotate`) interpret region rectangles in unrotated page space.
- The encrypted-sample decrypt path and native print dialog behavior are verified manually.
