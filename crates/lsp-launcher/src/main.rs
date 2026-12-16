//! IA2 language service. Each editor connection owns a process and a bounded
//! set of in-memory buffers. A document URI never grants filesystem access.
#![forbid(unsafe_code)]
mod document;
mod query;
mod session;

use serde_json::{json, Value};
use std::io::{self, BufRead, ErrorKind, Read, Write};
use std::process::ExitCode;

const MAX_HEADER: usize = 8 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;

fn read_frame(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut header = input.take(MAX_HEADER as u64);
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if header.read_line(&mut line)? == 0 && header.limit() == MAX_HEADER as u64 {
            return Ok(None);
        }
        if !line.ends_with("\r\n") {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "truncated or oversized LSP header",
            ));
        }
        if line == "\r\n" {
            break;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "invalid field"))?;
        if key.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "duplicate Content-Length",
                ));
            }
            length = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&n| n <= MAX_BODY);
            if length.is_none() {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "invalid Content-Length",
                ));
            }
        }
    }
    let size =
        length.ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing Content-Length"))?;
    let mut buf = vec![0; size];
    input.read_exact(&mut buf)?;
    Ok(Some(buf))
}

/// Private prelude on the server's pipe only. The manifest holds logical
/// URIs and ETags. Separate raw frames avoid JSON escaping large ST files.
/// Normal stdio clients start directly with an LSP initialize request.
fn read_project(input: &mut impl BufRead) -> io::Result<Vec<document::Source>> {
    let invalid = || io::Error::new(ErrorKind::InvalidData, "invalid ST project snapshot");
    let entries: Vec<(String, String)> =
        serde_json::from_slice(&read_frame(input)?.ok_or_else(invalid)?)?;
    if entries.len() > 4096 {
        return Err(invalid());
    }
    let mut files = Vec::with_capacity(entries.len());
    let mut seen = std::collections::HashSet::new();
    let mut remaining = MAX_BODY;
    for (uri, tag) in entries {
        if uri.is_empty() || uri.len() > 8192 || !seen.insert(uri.clone()) {
            return Err(invalid());
        }
        let bytes = read_frame(input)?.ok_or_else(invalid)?;
        remaining = remaining.checked_sub(bytes.len()).ok_or_else(invalid)?;
        let text = String::from_utf8(bytes).map_err(|_| invalid())?;
        files.push(document::Source { uri, tag, text });
    }
    Ok(files)
}

// Serialize before writing the header. If the escaped strings or request
// ID push a result over the wire limit, no partial frame has been sent.
struct Frame(Vec<u8>);

impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_BODY - self.0.len() {
            return Err(ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_frame(
    out: &mut impl Write,
    response: &impl serde::Serialize,
    id: Option<&Value>,
) -> io::Result<()> {
    let mut frame = Frame(Vec::with_capacity(256));
    if let Err(error) = serde_json::to_writer(&mut frame, response) {
        let Some(id) = id.filter(|_| error.io_error_kind() == Some(ErrorKind::FileTooLarge)) else {
            return Err(error.into());
        };
        frame.0.clear();
        let failure = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32803,
            "message":"Response exceeds the 16 MiB message limit"}});
        serde_json::to_writer(&mut frame, &failure)?;
    }
    write!(out, "Content-Length: {}\r\n\r\n", frame.0.len())?;
    out.write_all(&frame.0)
}

fn serve(input: &mut impl BufRead, out: &mut impl Write) -> io::Result<ExitCode> {
    let sources = if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--project-input")
    {
        read_project(input)?
    } else {
        Vec::new()
    };
    let snapshot = document::Snapshot::parse(&sources);
    let mut session = session::Session::new(document::Workspace::new(&sources, snapshot.as_ref()));
    while let Some(body) = read_frame(input)? {
        let packet = serde_json::from_slice::<Value>(&body);
        drop(body);
        let action = match packet {
            Ok(message) => session.handle(message),
            Err(_) => session::Action::Reply(vec![
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ]),
        };
        match action {
            session::Action::Exit(status) => return Ok(status),
            session::Action::Result(result) => write_frame(out, &result, Some(&result.id))?,
            session::Action::Reply(messages) => {
                for message in messages {
                    write_frame(out, &message, None)?;
                }
            }
        }
        out.flush()?;
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version" || arg == "-V")
    {
        println!("lsp-launcher {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    serve(&mut io::stdin().lock(), &mut io::stdout().lock()).unwrap_or_else(|e| {
        eprintln!("IA2 language service: {e}");
        ExitCode::FAILURE
    })
}
