//! HTTP for WebDAV places on Linux: [`arke_remote::dav::Transport`] over ureq (the part of Arke
//! that WinHTTP is on Windows, `arke-remote`'s `http.rs`). The distribution's certificate store and
//! the environment's proxy apply; a certificate the system doesn't trust is
//! [`RemoteError::Certificate`], which the app turns into its "allow this server" question, and
//! plain `http` is sent when the layer above allows it for that place. Blocking; background
//! threads only.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use arke_remote::dav::{Body, Progress, Request, Transport};
use arke_remote::{RemoteError, RemoteResult};
use ureq::SendBody;

use super::http::{Options, agent, describe, describe_io, error_text, host_of};

/// The size of the pieces a download is read in.
const CHUNK: usize = 256 * 1024;

/// HTTP for WebDAV, one client (and its connections) for the app's lifetime.
pub struct UreqTransport {
    /// Shared by every request.
    agent: ureq::Agent,
}

impl UreqTransport {
    /// Makes the client (no network access yet).
    ///
    /// # Errors
    ///
    /// The client can't be set up: the system's certificates can't be loaded.
    pub fn new() -> RemoteResult<Self> {
        let agent = agent(
            "Arke",
            None,
            Options {
                https_only: false,
                keep_login_on_redirect: true,
                connect: Duration::from_secs(10),
            },
        )
        .map_err(|e| RemoteError::Server(error_text(&e)))?;
        Ok(Self { agent })
    }

    /// Sends `builder` with `body` and returns the response.
    fn run(
        &self,
        builder: ureq::http::request::Builder,
        body: SendBody<'_>,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let request = builder.body(body)?;
        self.agent.run(request)
    }
}

/// An upload's source: counts what goes out for the progress callback, which can stop it, and
/// remembers why it stopped, as ureq only reports "I/O error" for what a reader fails with.
struct Upload<'a> {
    /// The caller's bytes.
    reader: &'a mut dyn Read,
    /// Bytes still to send (the `Content-Length` promised them, no more).
    left: u64,
    /// Bytes sent so far.
    sent: u64,
    /// The caller's progress callback; `false` stops.
    progress: &'a mut dyn FnMut(u64) -> bool,
    /// Why reading stopped: the user's cancel, or the source's own failure.
    stopped: Option<RemoteError>,
}

impl Read for Upload<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let want = usize::try_from(self.left).map_or(buf.len(), |left| left.min(buf.len()));
        let read = match self.reader.read(&mut buf[..want]) {
            Ok(0) => {
                // The source ended before the length it promised: sending on would corrupt
                // the file on the server.
                self.stopped = Some(RemoteError::Lost);
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(read) => read,
            Err(err) => {
                self.stopped = Some(RemoteError::Local(io::Error::new(
                    err.kind(),
                    err.to_string(),
                )));
                return Err(err);
            }
        };
        self.left -= read as u64;
        self.sent += read as u64;
        if (self.progress)(self.sent) {
            Ok(read)
        } else {
            self.stopped = Some(RemoteError::Cancelled);
            Err(io::Error::other("cancelled"))
        }
    }
}

impl Transport for UreqTransport {
    fn send(
        &self,
        request: Request<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<u16> {
        let Request {
            method,
            url,
            headers,
            body,
        } = request;
        let host = host_of(&url).to_owned();
        let mut builder = ureq::http::Request::builder()
            .method(method)
            .uri(url.as_str());
        for (name, value) in &headers {
            builder = builder.header(*name, value.as_str());
        }
        // Each arm sends the whole request. What stopped an upload is known only there.
        let (sent, stopped) = match body {
            Body::Empty => (self.run(builder, SendBody::none()), None),
            Body::Bytes(bytes) => {
                let mut rest: &[u8] = bytes;
                builder = builder.header("Content-Length", bytes.len());
                (self.run(builder, SendBody::from_reader(&mut rest)), None)
            }
            Body::Stream { reader, len } => {
                builder = builder.header("Content-Length", len);
                let mut upload = Upload {
                    reader,
                    left: len,
                    sent: 0,
                    progress: &mut *progress,
                    stopped: None,
                };
                let sent = self.run(builder, SendBody::from_reader(&mut upload));
                (sent, upload.stopped.take())
            }
        };
        let mut response = match sent {
            Ok(response) => response,
            Err(err) => return Err(stopped.unwrap_or_else(|| describe(&err, &host))),
        };
        let status = response.status().as_u16();
        // Error bodies are HTML pages: not worth reading.
        if !(200..300).contains(&status) {
            return Ok(status);
        }
        let mut reader = response.body_mut().as_reader();
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(describe_io(&err, &host)),
            };
            out.write_all(&buf[..read])?;
            done += read as u64;
            if !progress(done) {
                return Err(RemoteError::Cancelled);
            }
        }
        Ok(status)
    }
}

/// The HTTP transport WebDAV uses: ureq with the system's certificates. `None` when it can't be
/// had (logged).
#[must_use]
pub fn webdav_transport() -> Option<Arc<dyn Transport>> {
    match UreqTransport::new() {
        Ok(http) => Some(Arc::new(http)),
        Err(err) => {
            log::error!("HTTP unavailable, WebDAV disabled: {err}");
            None
        }
    }
}
