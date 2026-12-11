use h3::server::RequestStream;
use hyper::body::{Body, Buf, Bytes};

pub struct H3IncomingServer<S, B>
where
    B: Buf,
    S: h3::quic::RecvStream,
{
    s: RequestStream<S, B>,
    data_done: bool,
    // Set once the stream reaches its terminal state (clean end-of-stream or a
    // stream error). Used by `Drop` to decide whether an early drop should reset
    // the receive side.
    finished: bool,
}

impl<S, B> H3IncomingServer<S, B>
where
    B: Buf,
    S: h3::quic::RecvStream,
{
    pub fn new(s: RequestStream<S, B>) -> Self {
        Self {
            s,
            data_done: false,
            finished: false,
        }
    }
}

impl<S, B> Drop for H3IncomingServer<S, B>
where
    B: Buf,
    S: h3::quic::RecvStream,
{
    fn drop(&mut self) {
        if !self.finished {
            // RFC 9114 section 4.1 permits a server that has produced a complete
            // response without consuming the request body to abort reading it,
            // but requires H3_NO_ERROR so the client keeps the response.
            self.s.stop_sending(h3::error::Code::H3_NO_ERROR);
        }
    }
}

impl<S, B> hyper::body::Body for H3IncomingServer<S, B>
where
    B: Buf,
    S: h3::quic::RecvStream,
{
    type Data = hyper::body::Bytes;

    type Error = h3::error::StreamError;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        if !self.data_done {
            tracing::trace!("server incomming poll_frame recv_data");
            match futures::ready!(self.s.poll_recv_data(cx)) {
                Ok(data_opt) => match data_opt {
                    Some(mut data) => {
                        let f = hyper::body::Frame::data(data.copy_to_bytes(data.remaining()));
                        std::task::Poll::Ready(Some(Ok(f)))
                    }
                    None => {
                        self.data_done = true;
                        // try again to get trailers
                        cx.waker().wake_by_ref();
                        std::task::Poll::Pending
                    }
                },
                Err(e) => {
                    self.finished = true;
                    std::task::Poll::Ready(Some(Err(e)))
                }
            }
        } else {
            tracing::trace!("server incomming poll_frame recv_trailers");
            match futures::ready!(self.s.poll_recv_trailers(cx)) {
                Ok(Some(tr)) => std::task::Poll::Ready(Some(Ok(hyper::body::Frame::trailers(tr)))),
                Ok(None) => {
                    self.finished = true;
                    std::task::Poll::Ready(None)
                }
                Err(e) => {
                    self.finished = true;
                    std::task::Poll::Ready(Some(Err(e)))
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        false
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        hyper::body::SizeHint::default()
    }
}

/// Stream the server response body to the peer over the send-side
/// `RequestStream`.
///
/// Response headers have already been sent by the caller, so an interrupted body
/// must reset the stream rather than let the peer see a graceful end-of-stream
/// for a truncated response. The send stream is wrapped in a reset-on-drop
/// guard: a body-source or transport failure resets with `H3_INTERNAL_ERROR`,
/// and a hard drop/abort of this future resets with the default
/// `H3_REQUEST_CANCELLED`. On normal completion the guard is disarmed after
/// `finish()` succeeds.
///
/// When the peer stops the response with `STOP_SENDING`, the body is dropped
/// and this returns `Ok(())`: the client cancelled the call, which is not a
/// server failure. The stop is observed while waiting for the next body frame
/// too, so an idle streaming body is dropped without waiting for it to produce
/// another frame.
pub async fn send_h3_server_body<BD, S>(
    w: &mut h3::server::RequestStream<<S as h3::quic::BidiStream<Bytes>>::SendStream, Bytes>,
    bd: BD,
) -> Result<(), crate::Error>
where
    BD: Body + 'static,
    BD::Error: Into<crate::Error>,
    <BD as Body>::Error: Into<crate::Error> + std::error::Error + Send + Sync,
    <BD as Body>::Data: Send + Sync,
    S: h3::quic::BidiStream<hyper::body::Bytes>,
{
    // Reset-on-drop guard: response headers may already have been sent, so an
    // interrupted body must reset the stream rather than let the peer see a
    // graceful end-of-stream for a truncated response. A peer stop leaves it
    // armed with `H3_REQUEST_CANCELLED`: QUIC answers `STOP_SENDING` with a
    // reset of its own (RFC 9000 section 3.5), so the guard's reset is only a
    // fallback there.
    let mut w = crate::send_guard::SendResetGuard::new(w);
    let mut p_b = std::pin::pin!(bd);
    // Cleared once the send side can no longer be stopped.
    let mut watch_stopped = true;
    loop {
        let next = futures::future::poll_fn(|cx| {
            if watch_stopped {
                match w.poll_stopped(cx) {
                    std::task::Poll::Ready(Ok(Some(code))) => {
                        return std::task::Poll::Ready(Next::Stopped(code));
                    }
                    std::task::Poll::Ready(Ok(None)) => watch_stopped = false,
                    std::task::Poll::Ready(Err(e)) => {
                        return std::task::Poll::Ready(Next::Failed(e));
                    }
                    std::task::Poll::Pending => {}
                }
            }
            p_b.as_mut().poll_frame(cx).map(Next::Frame)
        })
        .await;
        let d = match next {
            Next::Frame(Some(d)) => d,
            Next::Frame(None) => break,
            Next::Stopped(code) => {
                tracing::debug!("client stopped the response with {code}, dropping the body");
                return Ok(());
            }
            Next::Failed(e) => {
                w.set_error_code(h3::error::Code::H3_INTERNAL_ERROR);
                return Err(e.into());
            }
        };
        // send body
        let d = match d {
            Ok(d) => d,
            Err(e) => {
                // Local body-source failure: reset with an internal error.
                w.set_error_code(h3::error::Code::H3_INTERNAL_ERROR);
                return Err(crate::Error::from(e));
            }
        };
        if d.is_data() {
            let mut d = d.into_data().ok().unwrap();
            tracing::trace!("serving request write data");
            // Bytes optimizes the shallow copy.
            if let Err(e) = w.send_data(d.copy_to_bytes(d.remaining())).await {
                return send_failed(&mut w, e);
            }
        } else if d.is_trailers() {
            let d = d.into_trailers().ok().unwrap();
            tracing::trace!("serving request write trailer: {:?}", d);
            if let Err(e) = w.send_trailers(d).await {
                return send_failed(&mut w, e);
            }
        }
    }
    // Close the stream gracefully.
    // This is technically only needed when not writing trailers.
    // But msquic-h3 requires stream be gracefully closed all the time.
    if let Err(e) = w.finish().await {
        return send_failed(&mut w, e);
    }
    // Normal completion: keep the graceful FIN, do not reset on drop.
    w.disarm();
    Ok(())
}

enum Next<F> {
    Frame(Option<F>),
    Stopped(h3::error::Code),
    Failed(h3::error::StreamError),
}

fn send_failed<W: crate::send_guard::StopSendStream>(
    w: &mut crate::send_guard::SendResetGuard<W>,
    e: h3::error::StreamError,
) -> Result<(), crate::Error> {
    // On the send half, a remote termination can only be the peer's
    // `STOP_SENDING`: the client cancelled the call.
    if let h3::error::StreamError::RemoteTerminate { code, .. } = e {
        tracing::debug!("client stopped the response with {code}");
        return Ok(());
    }
    w.set_error_code(h3::error::Code::H3_INTERNAL_ERROR);
    Err(e.into())
}
