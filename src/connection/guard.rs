use std::fmt;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use async_imap::imap_proto::{Response, Status};
use nom::Needed;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, Sleep, sleep};

/// The most a guarded stream reads.
pub(crate) struct Limits {
    /// Bytes in one response, a message's literal included.
    pub response: usize,
    /// Bytes in the whole run.
    pub total: usize,
}

/// The server's side of the connection, read ahead of async-imap.
///
/// async-imap grows its buffer to whatever size a literal claims, up to 512 MiB, before any of
/// those bytes arrive. So the guard reads the server's bytes first, and asks imap-proto, the
/// parser async-imap uses, what each response needs: async-imap gets a response only once it
/// parses whole, and a response that would need more than [`Limits::response`] fails the run as
/// `InvalidData` before async-imap sees any of it. Asking the parser, rather than scanning for
/// `{N}`, leaves nothing for a server to hide a literal in, such as an extension's attribute that
/// imap-proto skips to its `)`.
///
/// It also counts the bytes against [`Limits::total`], fails a read after the server is silent
/// for the read timeout as `TimedOut`, and, when the server closes the connection after a `BYE`,
/// fails the read as `ConnectionAborted` with the `BYE`'s text, so a `BYE [UNAVAILABLE]` reads as
/// a rate limit rather than a lost connection.
pub(crate) struct Guarded<S> {
    inner: S,
    /// Read from the server and not yet taken by async-imap: whole responses, `ready` bytes of
    /// them, then the start of the next one.
    buffer: Vec<u8>,
    ready: usize,
    /// The bytes of the next response to wait for before parsing it again, as async-imap does.
    needs: usize,
    limits: Limits,
    read: usize,
    timeout: Duration,
    deadline: Pin<Box<Sleep>>,
    bye: Option<String>,
}

impl<S> Guarded<S> {
    pub(crate) fn new(inner: S, limits: Limits, timeout: Duration) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
            ready: 0,
            needs: 0,
            limits,
            read: 0,
            timeout,
            deadline: Box::pin(sleep(timeout)),
            bye: None,
        }
    }

    fn wait_again(&mut self) {
        let deadline = Instant::now() + self.timeout;
        self.deadline.as_mut().reset(deadline);
    }

    /// Takes `bytes` from the server, and marks the responses they complete as ready.
    fn receive(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.read += bytes.len();
        if self.read > self.limits.total {
            return Err(misbehaved(
                "The server sent more than the run's byte limit.",
            ));
        }
        self.buffer.extend_from_slice(bytes);

        while self.buffer.len() - self.ready >= self.needs {
            let next = &self.buffer[self.ready..];
            match Response::parse(next) {
                Ok((rest, response)) => {
                    if let Response::Data {
                        status: Status::Bye,
                        outcome,
                    } = response
                    {
                        self.bye = Some(outcome.information.unwrap_or_default().into_owned());
                    }
                    self.ready += next.len() - rest.len();
                    self.needs = 0;
                }
                Err(nom::Err::Incomplete(needed)) => {
                    let more = match needed {
                        Needed::Size(more) => more.get(),
                        Needed::Unknown => 1,
                    };
                    if next.len().saturating_add(more) > self.limits.response {
                        return Err(misbehaved(
                            "The server sent a response over the size limit.",
                        ));
                    }
                    self.needs = next.len() + more;
                    break;
                }
                Err(_) => return Err(misbehaved("The server sent a response that doesn't parse.")),
            }
        }
        Ok(())
    }
}

fn misbehaved(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl<S: AsyncRead + Unpin> AsyncRead for Guarded<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        loop {
            if this.ready > 0 {
                let taken = this.ready.min(out.remaining());
                out.put_slice(&this.buffer[..taken]);
                this.buffer.drain(..taken);
                this.ready -= taken;
                return Poll::Ready(Ok(()));
            }

            let mut chunk = [0; 16 * 1024];
            let mut chunk = ReadBuf::new(&mut chunk);
            match Pin::new(&mut this.inner).poll_read(cx, &mut chunk) {
                Poll::Pending => {
                    ready!(this.deadline.as_mut().poll(cx));
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "The server stopped responding.",
                    )));
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Ready(Ok(())) if chunk.filled().is_empty() => {
                    return Poll::Ready(match this.bye.take() {
                        Some(text) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, text)),
                        None => Ok(()),
                    });
                }
                Poll::Ready(Ok(())) => {
                    this.wait_again();
                    this.receive(chunk.filled())?;
                }
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Guarded<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let written = ready!(Pin::new(&mut this.inner).poll_write(cx, bytes))?;
        // A command was sent, so its response is due from now.
        this.wait_again();
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl<S> fmt::Debug for Guarded<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guarded")
            .field("read", &self.read)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, duplex, join, sink};

    use super::{Guarded, Limits};

    const LIMITS: Limits = Limits {
        response: 1024 * 1024,
        total: 4 * 1024 * 1024,
    };

    /// What async-imap would read from a server that sends `bytes`, until the guard stops it.
    async fn read(bytes: &[u8], limits: Limits) -> (Vec<u8>, io::Result<()>) {
        let server = join(bytes, sink());
        let mut guarded = Guarded::new(server, limits, Duration::from_secs(30));
        let mut taken = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            match guarded.read(&mut buffer).await {
                Ok(0) => return (taken, Ok(())),
                Ok(n) => taken.extend_from_slice(&buffer[..n]),
                Err(error) => return (taken, Err(error)),
            }
        }
    }

    #[tokio::test]
    async fn hands_over_whole_responses() {
        let server = b"* OK [CAPABILITY IMAP4rev1] ready\r\n\
            * 1 FETCH (UID 7 BODY[] {11}\r\nhello\r\nyou!)\r\n\
            A1 OK done\r\n";

        let (taken, result) = read(server, LIMITS).await;

        assert!(result.is_ok());
        assert_eq!(taken, server);
    }

    #[tokio::test]
    async fn refuses_a_huge_literal_before_async_imap_sees_it() {
        let greeting = b"* OK ready\r\n".as_slice();
        let server = [greeting, b"* 1 FETCH (BODY[] {4000000000}\r\nxxxx"].concat();

        let (taken, result) = read(&server, LIMITS).await;

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(taken.len() <= greeting.len());
    }

    #[tokio::test]
    async fn finds_a_literal_where_a_scanner_would_skip() {
        // imap-proto reads an unknown attribute's value up to its `)`, so `{30}` is no literal
        // to it, and the next response's literal is real. A scanner that skipped 30 bytes after
        // `{30}` would miss it.
        let first = b"* 1 FETCH (XFOO ({30}\r\n))\r\n".as_slice();
        let server = [first, b"* 2 FETCH (BODY[] {500000000}\r\n"].concat();

        let (taken, result) = read(&server, LIMITS).await;

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(taken.len() <= first.len());
    }

    #[tokio::test]
    async fn stops_at_the_run_byte_limit() {
        let server = b"* OK still here\r\n".repeat(1000);
        let limits = Limits {
            total: 4096,
            ..LIMITS
        };

        let (taken, result) = read(&server, limits).await;

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(taken.len() <= 4096);
    }

    #[tokio::test]
    async fn refuses_an_endless_line() {
        let server = [b"* OK ".as_slice(), &[b'a'; 2 * 1024 * 1024]].concat();

        let (_, result) = read(&server, LIMITS).await;

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn a_bye_says_why_the_connection_closed() {
        let (taken, result) = read(b"* BYE [UNAVAILABLE] Try later\r\n", LIMITS).await;

        let error = result.unwrap_err();
        assert_eq!(taken, b"* BYE [UNAVAILABLE] Try later\r\n");
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        assert!(error.to_string().contains("[UNAVAILABLE]"));
    }

    #[tokio::test(start_paused = true)]
    async fn times_out_when_the_server_goes_quiet() {
        let (_server, client) = duplex(64);
        let mut guarded = Guarded::new(client, LIMITS, Duration::from_secs(30));

        let error = guarded.read(&mut [0; 64]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
