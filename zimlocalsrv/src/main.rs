use libzim_rs::{Dirent, DirentData, ZimFile, parse_zim};
use std::env;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::thread;
use tiny_http::{Header, Method, Request, Response, Server};

const WORKER_THREADS: usize = 4;
const SEARCH_PATH: &str = "/-/search";
/// Maximum number of results on the search page.
const SEARCH_LIMIT: usize = 50;
/// Maximum number of entries listed for an archive without a main page.
const INDEX_LIMIT: usize = 200;

struct Args {
    path: String,
    port: u16,
    open_browser: bool,
}

fn print_usage(program: &str) -> ! {
    let _ = writeln!(io::stderr(), "Usage: {program} <zim-file> [--port N] [--no-open]");
    std::process::exit(2);
}

fn parse_args(args: &[String]) -> Option<Args> {
    let mut path = None;
    let mut port = 0;
    let mut open_browser = true;

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--port" => port = iter.next()?.parse().ok()?,
            "--no-open" => open_browser = false,
            other if other.starts_with('-') => return None,
            // There can be only one path
            other => {
                if path.replace(other.to_string()).is_some() {
                    return None;
                }
            }
        }
    }

    Some(Args {
        path: path?,
        port,
        open_browser,
    })
}

fn main() -> ExitCode {
    let program = env::args().next().unwrap_or_else(|| "zimlocalsrv".to_string());
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(args) = parse_args(&args) else {
        print_usage(&program);
    };

    let zim = match parse_zim(&args.path) {
        Ok(z) => Arc::new(z),
        Err(e) => {
            let _ = writeln!(io::stderr(), "Error: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Listen on loopback only, so the archive isn't exposed to the network.
    // Port 0 lets the OS pick a free port.
    let server = match Server::http(("127.0.0.1", args.port)) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            let _ = writeln!(io::stderr(), "Error: cannot listen on port {}: {e}", args.port);
            return ExitCode::FAILURE;
        }
    };
    let port = server.server_addr().to_ip().map_or(args.port, |addr| addr.port());
    let url = format!("http://127.0.0.1:{port}/");

    println!("Serving {} at {url}", args.path);
    println!("Title search: {url}{}", &SEARCH_PATH[1..]);
    println!("Press Ctrl+C to stop.");

    let workers: Vec<_> = (0..WORKER_THREADS)
        .map(|_| {
            let server = Arc::clone(&server);
            let zim = Arc::clone(&zim);
            thread::spawn(move || {
                loop {
                    match server.recv() {
                        Ok(request) => serve(&zim, request),
                        Err(e) => {
                            let _ = writeln!(io::stderr(), "Connection error: {e}");
                        }
                    }
                }
            })
        })
        .collect();

    if args.open_browser {
        open_browser(&url);
    }

    for worker in workers {
        let _ = worker.join();
    }
    ExitCode::SUCCESS
}

fn serve(zim: &ZimFile, request: Request) {
    // tiny_http leaves out the body when answering HEAD.
    let reply = match request.method() {
        Method::Get | Method::Head => handle(zim, request.url()),
        _ => Reply::error(405, "Method Not Allowed", "Only GET and HEAD are supported."),
    };

    let mut response = Response::from_data(reply.body).with_status_code(reply.status);
    for (name, value) in &reply.headers {
        if let Ok(header) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response.add_header(header);
        }
    }
    let _ = request.respond(response);
}

/// An HTTP response, kept separate from the server library so another front
/// end (for example a webview) could reuse [`handle`].
#[derive(Debug)]
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn ok(content_type: &str, body: Vec<u8>) -> Self {
        Reply {
            status: 200,
            headers: vec![("Content-Type", content_type.to_string())],
            body,
        }
    }

    fn html(status: u16, html: String) -> Self {
        Reply {
            status,
            headers: vec![("Content-Type", "text/html; charset=utf-8".to_string())],
            body: html.into_bytes(),
        }
    }

    /// Redirect to the archive entry at `path`. A redirect, rather than serving
    /// the target directly, keeps the target's relative links working.
    fn redirect(path: &str) -> Self {
        Reply {
            status: 302,
            headers: vec![("Location", format!("/{}", percent_encode(path)))],
            body: Vec::new(),
        }
    }

    fn error(status: u16, title: &str, message: &str) -> Self {
        let body = format!("<p>{}</p>", html_escape(message));
        Reply::html(status, page(&format!("{status} {title}"), "", &body))
    }

    fn not_found(path: &str) -> Self {
        Reply::error(
            404,
            "Not Found",
            &format!("There is no entry \"{path}\" in this archive."),
        )
    }
}

/// Answer a GET request for `url`, a path with an optional query string.
///
/// Archive entries are served at the root (`/{path}`), so the relative links
/// inside the archive's HTML work as they are.
fn handle(zim: &ZimFile, url: &str) -> Reply {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    match path {
        "/" => home(zim),
        SEARCH_PATH => search(zim, &query_param(query, "q").unwrap_or_default()),
        _ => entry(zim, path.strip_prefix('/').unwrap_or(path)),
    }
}

fn home(zim: &ZimFile) -> Reply {
    if let Some(main) = zim.main_entry_index().map(|idx| &zim.dirents[idx])
        && main.namespace == 'C'
    {
        return Reply::redirect(&main.url);
    }

    let mut body = String::from("<p>This archive has no main page. Its first articles are:</p>");
    body.push_str(&entry_list(html_articles(zim).take(INDEX_LIMIT)));
    Reply::html(200, page(&archive_title(zim), "", &body))
}

fn search(zim: &ZimFile, query: &str) -> Reply {
    let query = query.trim();
    if query.is_empty() {
        return Reply::html(200, page("Search", "", ""));
    }

    // Titles that start with the query come first; otherwise matches keep
    // archive (path) order. The key is `false` for those prefix matches.
    let needle = query.to_lowercase();
    let mut matches: Vec<(bool, &Dirent)> = html_articles(zim)
        .filter_map(|d| {
            let title = d.get_title().to_lowercase();
            title.contains(&needle).then_some((!title.starts_with(&needle), d))
        })
        .collect();
    matches.sort_by_key(|&(not_prefix, _)| not_prefix);

    let total = matches.len();
    let shown = matches.into_iter().take(SEARCH_LIMIT).map(|(_, d)| d);
    let body = match total {
        0 => "<p>No titles match.</p>".to_string(),
        n if n > SEARCH_LIMIT => format!(
            "<p>Showing the first {SEARCH_LIMIT} of {n} matches.</p>{}",
            entry_list(shown)
        ),
        _ => entry_list(shown),
    };
    Reply::html(200, page(&format!("Search: {query}"), query, &body))
}

fn entry(zim: &ZimFile, raw_path: &str) -> Reply {
    let Some(path) = percent_decode(raw_path) else {
        return Reply::error(400, "Bad Request", "The path is not valid UTF-8.");
    };
    let Some(idx) = zim.find_entry_index('C', &path) else {
        return Reply::not_found(&path);
    };

    let dirent = &zim.dirents[idx];
    match dirent.data {
        DirentData::Content { .. } => match zim.get_content(dirent) {
            Some(body) => {
                let mime = zim
                    .get_mime_type(dirent.mime_type)
                    .unwrap_or("application/octet-stream");
                Reply::ok(mime, body)
            }
            None => Reply::error(
                500,
                "Internal Server Error",
                "Could not read this entry. Its cluster may be corrupt or use a compression \
                 other than zstd, which is not supported.",
            ),
        },
        DirentData::Redirect { .. } => match zim.resolve_redirects(idx).map(|i| &zim.dirents[i]) {
            Some(target) if target.namespace == 'C' => Reply::redirect(&target.url),
            _ => Reply::not_found(&path),
        },
        DirentData::LinkTarget | DirentData::Deleted => Reply::not_found(&path),
    }
}

/// Content entries in the `C` namespace with an HTML MIME type.
fn html_articles(zim: &ZimFile) -> impl Iterator<Item = &Dirent> {
    zim.dirents.iter().filter(|d| {
        d.namespace == 'C'
            && d.is_article()
            && zim
                .get_mime_type(d.mime_type)
                .is_some_and(|m| m.starts_with("text/html"))
    })
}

fn archive_title(zim: &ZimFile) -> String {
    zim.get_metadata_str("Title")
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "ZIM archive".to_string())
}

fn entry_list<'a>(entries: impl Iterator<Item = &'a Dirent>) -> String {
    let mut html = String::from("<ul>");
    for d in entries {
        let href = html_escape(&percent_encode(&d.url));
        let _ = write!(html, "<li><a href=\"/{href}\">{}</a></li>", html_escape(d.get_title()));
    }
    html.push_str("</ul>");
    html
}

/// A complete HTML page with a search box. `body` must already be HTML.
fn page(title: &str, query: &str, body: &str) -> String {
    let title = html_escape(title);
    let query = html_escape(query);
    format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font-family:sans-serif;max-width:50em;margin:2em auto;padding:0 1em}}</style>\
         </head><body><form action=\"{SEARCH_PATH}\"><a href=\"/\">Main page</a> \
         <input type=\"search\" name=\"q\" value=\"{query}\" placeholder=\"Search titles\"> \
         <button>Search</button></form><h1>{title}</h1>{body}</body></html>"
    )
}

/// Value of `name` in a URL query string, decoded as a form value (`+` is a space).
fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == name {
            percent_decode(&value.replace('+', " "))
        } else {
            None
        }
    })
}

/// Percent-encode an archive path for a URL. Characters allowed in a URL path,
/// including `/`, are kept as they are.
fn percent_encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/!$&'()*+,;=:@".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Decode `%XX` escapes, leaving malformed ones as they are. Returns `None` if
/// the result is not valid UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let hex = |b: Option<&u8>| b.and_then(|&b| (b as char).to_digit(16));

    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (hex(bytes.get(i + 1)), hex(bytes.get(i + 2)))
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Open `url` in the default web browser without waiting for it.
fn open_browser(url: &str) {
    let mut command = if cfg!(target_os = "windows") {
        let mut c = Command::new("cmd");
        // The empty argument is the window title `start` expects first.
        c.args(["/C", "start", ""]);
        c
    } else if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    command.arg(url);

    let url = url.to_string();
    thread::spawn(move || match command.status() {
        Ok(status) if status.success() => {}
        _ => {
            let _ = writeln!(io::stderr(), "Could not open a web browser; open {url} manually.");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_parse_args() {
        let a = parse_args(&args(&["a.zim"])).unwrap();
        assert_eq!((a.path.as_str(), a.port, a.open_browser), ("a.zim", 0, true));

        let a = parse_args(&args(&["--port", "8080", "a.zim", "--no-open"])).unwrap();
        assert_eq!((a.path.as_str(), a.port, a.open_browser), ("a.zim", 8080, false));

        assert!(parse_args(&args(&[])).is_none());
        assert!(parse_args(&args(&["a.zim", "b.zim"])).is_none());
        assert!(parse_args(&args(&["a.zim", "--port"])).is_none());
        assert!(parse_args(&args(&["a.zim", "--port", "x"])).is_none());
        assert!(parse_args(&args(&["a.zim", "--bogus"])).is_none());
    }

    #[test]
    fn test_percent_encode() {
        assert_eq!(percent_encode("Ray_Charles_(album)"), "Ray_Charles_(album)");
        assert_eq!(percent_encode("_res_/style.css"), "_res_/style.css");
        assert_eq!(percent_encode("a b?c#d%e\"f"), "a%20b%3Fc%23d%25e%22f");
        assert_eq!(percent_encode("Café"), "Caf%C3%A9");
    }

    #[test]
    fn test_percent_decode() {
        assert_eq!(percent_decode("a%20b%3Fc").as_deref(), Some("a b?c"));
        assert_eq!(percent_decode("Caf%C3%A9").as_deref(), Some("Café"));
        assert_eq!(percent_decode("Caf%c3%a9").as_deref(), Some("Café"));
        // `+` is literal in a path.
        assert_eq!(percent_decode("C++").as_deref(), Some("C++"));
        // Malformed escapes are kept.
        assert_eq!(percent_decode("100%").as_deref(), Some("100%"));
        assert_eq!(percent_decode("%zz%4").as_deref(), Some("%zz%4"));
        assert_eq!(percent_decode("%+5").as_deref(), Some("%+5"));
        // Invalid UTF-8.
        assert_eq!(percent_decode("%C3"), None);
    }

    #[test]
    fn test_percent_round_trip() {
        for path in ["Ray Charles/Café?#%", "日本語", "-/search", "a+b&c=d"] {
            assert_eq!(percent_decode(&percent_encode(path)).as_deref(), Some(path));
        }
    }

    #[test]
    fn test_query_param() {
        assert_eq!(query_param("q=ray+charles", "q").as_deref(), Some("ray charles"));
        assert_eq!(query_param("x=1&q=caf%C3%A9", "q").as_deref(), Some("café"));
        assert_eq!(query_param("q=a%2Bb", "q").as_deref(), Some("a+b"));
        assert_eq!(query_param("q", "q").as_deref(), Some(""));
        assert_eq!(query_param("qq=1", "q"), None);
        assert_eq!(query_param("", "q"), None);
    }

    #[test]
    fn test_html_escape() {
        assert_eq!(
            html_escape("<a href=\"x\">'&'</a>"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }
}
