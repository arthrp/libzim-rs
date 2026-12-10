# zimlocalsrv

Local web server for browsing a [ZIM](https://wiki.openzim.org/wiki/ZIM_file_format) file in your web browser, similar to `kiwix-serve`. Built on [libzim-rs](../libzim-rs).

## Usage

```bash
cargo run --manifest-path zimlocalsrv/Cargo.toml -- path/to/file.zim
```

Or after installing from this directory:

```bash
cargo install --path zimlocalsrv
zimlocalsrv path/to/file.zim
```

The server listens on `127.0.0.1` only, on a random free port, and opens the archive's main page in your default browser. Options:

- `--port N` listens on port `N` instead of a random one.
- `--no-open` does not open a browser; open the printed URL yourself.

```bash
zimlocalsrv path/to/file.zim --port 8080 --no-open
```

Press Ctrl+C to stop the server.

## URLs

- `/` redirects to the archive's main page. If the archive has none, it lists the first articles.
- `/{path}` serves the entry at `{path}` in the `C` namespace, so the archive's own relative links work. Redirect entries answer with an HTTP redirect.
- `/-/search?q=...` lists up to 50 articles whose title contains the query (case-insensitive). Titles that start with the query come first.

## Limitations

- Only clusters that are uncompressed or zstd-compressed can be read. That covers recent Kiwix archives; entries in older XZ/LZMA archives answer with an error.
- Only archives with the new namespace layout (content in `C`) are supported.
- Search matches titles only. Full-text search (Xapian) isn't supported.
- The whole entry table is loaded when the archive is opened. That is fast for archives with up to a few hundred thousand entries, but very large archives (such as full Wikipedia) are slow to open and use a lot of memory.
