//! Integration tests: axum-h3 drops the handler, or the response body it
//! returned, when the client stops the response while it is still being
//! produced.

use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::State;
use axum::routing::{get, post};
use http::{Request, Uri};
use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Senders for one request: the first fires when the handler starts, the
/// second when the handler is dropped.
type HandlerSignals = Arc<Mutex<Option<(oneshot::Sender<()>, oneshot::Sender<()>)>>>;

/// Sends on the wrapped channel when dropped.
struct SignalOnDrop(Option<oneshot::Sender<()>>);

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// Never completes, so only cancellation can end it.
async fn endless_handler(State(signals): State<HandlerSignals>) -> axum::http::StatusCode {
    let (started, dropped) = signals.lock().unwrap().take().expect("one request");
    let _dropped = SignalOnDrop(Some(dropped));
    started.send(()).unwrap();
    std::future::pending().await
}

#[tokio::test]
#[test_log::test]
async fn server_drops_handler_when_client_stops_response() {
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let ep = crate::make_quinn_server_endpoint(addr);
    let uri: Uri = format!("https://{}/", ep.local_addr().unwrap())
        .parse()
        .unwrap();
    let acceptor = h3_util::quinn::H3QuinnAcceptor::new(ep);
    let connector = h3_util::quinn::H3QuinnConnector::new(
        uri.clone(),
        "localhost".to_string(),
        crate::make_test_quinn_client_endpoint(),
    );

    server_drops_handler(acceptor, connector, uri).await;
}

#[tokio::test]
#[test_log::test]
async fn s2n_server_drops_handler_when_client_stops_response() {
    let server = h3_util::s2n::s2n_quic::Server::builder()
        .with_tls(
            h3_util::s2n::s2n_quic::provider::tls::rustls::server::Server::from(
                crate::make_rustls_server_config(),
            ),
        )
        .unwrap()
        .with_io("127.0.0.1:0")
        .unwrap()
        .start()
        .unwrap();
    let uri: Uri = format!("https://{}/", server.local_addr().unwrap())
        .parse()
        .unwrap();
    let acceptor = h3_util::s2n::server::H3S2nAcceptor::new(server);
    let connector = h3_util::s2n::client::H3S2nConnector::new(
        uri.clone(),
        "localhost".to_string(),
        crate::make_test_s2n_client_endpoint(),
    );

    server_drops_handler(acceptor, connector, uri).await;
}

/// Serves `endless_handler` with axum-h3 on `acceptor`, cancels a call to it
/// through `connector` once the handler runs, and asserts that the server
/// drops the handler.
async fn server_drops_handler(
    acceptor: impl h3_util::server::H3Acceptor + Send + 'static,
    connector: impl h3_util::client::H3Connector,
    uri: Uri,
) {
    let (started_tx, started_rx) = oneshot::channel();
    let (dropped_tx, dropped_rx) = oneshot::channel();
    let signals: HandlerSignals = Arc::new(Mutex::new(Some((started_tx, dropped_tx))));

    let app = axum::Router::new()
        .route("/", post(endless_handler))
        .with_state(signals);
    let token = CancellationToken::new();
    let token_cp = token.clone();
    let server = tokio::spawn(async move {
        axum_h3::H3Router::new(app)
            .serve_with_shutdown(acceptor, async move { token_cp.cancelled().await })
            .await
            .unwrap();
    });

    let channel = h3_util::client::H3Connection::new(connector, uri.clone(), None);
    let mut client = h3_util::client::H3Client::new(channel);
    let body = http_body_util::Full::new(Bytes::from_static(b"request"))
        .map_err(|_: std::convert::Infallible| -> h3_util::Error { unreachable!() })
        .boxed();
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .body(body)
        .unwrap();

    // Cancel the call once the handler runs.
    tokio::select! {
        res = client.send(req) => panic!("the call ended before it was cancelled: {:?}", res.map(|r| r.status())),
        _ = started_rx => {}
    }

    tokio::time::timeout(Duration::from_secs(5), dropped_rx)
        .await
        .expect("the server kept running the handler after the client stopped the response")
        .unwrap();

    token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

/// Response body that yields one chunk and then stays idle, like a server
/// stream waiting for its next message.
struct OneChunkThenIdle {
    chunk: Option<Bytes>,
    _dropped: SignalOnDrop,
}

impl Body for OneChunkThenIdle {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.chunk.take() {
            Some(chunk) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            None => Poll::Pending,
        }
    }
}

#[tokio::test]
#[test_log::test]
async fn server_drops_idle_body_when_client_stops_response() {
    let (dropped_tx, dropped_rx) = oneshot::channel();
    let dropped_tx = Arc::new(Mutex::new(Some(dropped_tx)));

    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let ep = crate::make_quinn_server_endpoint(addr);
    let listen_addr = ep.local_addr().unwrap();
    let acceptor = h3_util::quinn::H3QuinnAcceptor::new(ep);
    let app = axum::Router::new().route(
        "/",
        get(move || {
            let dropped_tx = dropped_tx.lock().unwrap().take().expect("one request");
            async move {
                axum::body::Body::new(OneChunkThenIdle {
                    chunk: Some(Bytes::from_static(b"first")),
                    _dropped: SignalOnDrop(Some(dropped_tx)),
                })
            }
        }),
    );
    let token = CancellationToken::new();
    let token_cp = token.clone();
    let server = tokio::spawn(async move {
        axum_h3::H3Router::new(app)
            .serve_with_shutdown(acceptor, async move { token_cp.cancelled().await })
            .await
            .unwrap();
    });

    let uri: Uri = format!("https://{listen_addr}/").parse().unwrap();
    let connector = h3_util::quinn::H3QuinnConnector::new(
        uri.clone(),
        "localhost".to_string(),
        crate::make_test_quinn_client_endpoint(),
    );
    let channel = h3_util::client::H3Connection::new(connector, uri.clone(), None);
    let mut client = h3_util::client::H3Client::new(channel);
    let body = http_body_util::Empty::<Bytes>::new()
        .map_err(|_: std::convert::Infallible| -> h3_util::Error { unreachable!() })
        .boxed();
    let req = Request::builder().uri(uri).body(body).unwrap();

    let res = client.send(req).await.unwrap();
    let mut res_body = res.into_body();
    let first = res_body.frame().await.unwrap().unwrap();
    assert_eq!(first.into_data().unwrap(), Bytes::from_static(b"first"));
    // Stops the response while the server body has nothing more to send.
    drop(res_body);

    tokio::time::timeout(Duration::from_secs(5), dropped_rx)
        .await
        .expect("the server kept the idle response body after the client stopped the response")
        .unwrap();

    token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}
