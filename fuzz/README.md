# Fuzz targets

Fuzzing for the parsers that read untrusted files in previews:

| Target | Feeds |
|---|---|
| `archive` | zip, tar and tar.gz listing |
| `text` | text sniffing and decoding, then syntax highlighting |
| `markdown` | Markdown to blocks, LaTeX math to Unicode |
| `image` | image headers and decoding, with size limits |

They run every night in CI (`.github/workflows/fuzz.yml`). To run one
locally on Linux or macOS:

```sh
cargo install cargo-fuzz
cargo +nightly fuzz run archive -- -max_total_time=60
```

A crash leaves its input in `fuzz/artifacts/<target>/`.
