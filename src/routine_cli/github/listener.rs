//! Loopback HTTP handling inside the isolated subprocess.

use super::MAX_BODY;
use crate::provider::RelayError;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::json;
use std::{convert::Infallible, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::{mpsc, oneshot},
};

type Message = (String, oneshot::Sender<StatusCode>);

pub(super) async fn run(port: u16) -> Result<u8, RelayError> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let (broker, requests) = mpsc::channel(16);
    tokio::select! {
        result = forward(requests) => result.map(|()| 0),
        result = listen(listener, broker) => result,
    }
}

async fn forward(requests: mpsc::Receiver<Message>) -> Result<(), RelayError> {
    forward_io(
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        requests,
    )
    .await
}

async fn forward_io<R, W>(
    input: R,
    mut output: W,
    mut requests: mpsc::Receiver<Message>,
) -> Result<(), RelayError>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    // `Lines::next_line` is cancel-safe in Tokio, unlike `read_line`, so a
    // cancelled select branch never leaves partial bytes in the reply buffer.
    let mut lines = input.lines();
    loop {
        let request = tokio::select! {
            result = lines.next_line() => {
                return match result? {
                    None => Ok(()),
                    Some(_) => Err("Unexpected response from the webhook broker.".into()),
                };
            }
            request = requests.recv() => request,
        };
        let Some((line, response)) = request else {
            return Ok(());
        };
        output.write_all(line.as_bytes()).await?;
        output.flush().await?;
        let Some(reply) = lines.next_line().await? else {
            return Ok(());
        };
        let status = reply
            .trim()
            .parse::<u16>()
            .ok()
            .and_then(|code| StatusCode::from_u16(code).ok())
            .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
        let _ = response.send(status);
    }
}

async fn listen(listener: TcpListener, broker: mpsc::Sender<Message>) -> Result<u8, RelayError> {
    eprintln!(
        "GitHub webhook listening at http://{}/github",
        listener.local_addr()?
    );
    loop {
        let (stream, _) = listener.accept().await?;
        let broker = broker.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let broker = broker.clone();
                async move {
                    let status = receive(request, &broker).await;
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(status)
                            .body(Full::new(Bytes::new()))
                            .expect("valid HTTP response"),
                    )
                }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

async fn receive(request: Request<Incoming>, broker: &mpsc::Sender<Message>) -> StatusCode {
    if request.uri().path() != "/github" {
        return StatusCode::NOT_FOUND;
    }
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED;
    }
    let (parts, body) = request.into_parts();
    let header = |name| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let Some(signature) = header("x-hub-signature-256")
        .filter(|value| value.len() == 71 && value.starts_with("sha256="))
    else {
        return StatusCode::UNAUTHORIZED;
    };
    let Some(name) = header("x-github-event") else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(id) = header("x-github-delivery") else {
        return StatusCode::BAD_REQUEST;
    };
    let Ok(Ok(body)) = tokio::time::timeout(
        Duration::from_secs(10),
        Limited::new(body, MAX_BODY).collect(),
    )
    .await
    else {
        return StatusCode::BAD_REQUEST;
    };
    let body = body.to_bytes();
    let Ok(body) = std::str::from_utf8(&body) else {
        return StatusCode::BAD_REQUEST;
    };
    let mut line =
        json!({"signature": signature, "name": name, "id": id, "body": body}).to_string();
    line.push('\n');
    let (reply, status) = oneshot::channel();
    if broker.try_send((line, reply)).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    status.await.unwrap_or(StatusCode::SERVICE_UNAVAILABLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn forward_io_routes_requests_and_replies_cancel_safely() {
        let (broker_tx, listener_rx) = tokio::io::duplex(256);
        let (listener_tx, mut broker_rx) = tokio::io::duplex(256);
        let (tx, rx) = mpsc::channel(4);

        let task =
            tokio::spawn(
                async move { forward_io(BufReader::new(listener_rx), listener_tx, rx).await },
            );

        let broker = tokio::spawn(async move {
            let mut broker_tx = broker_tx;
            let mut lines = BufReader::new(&mut broker_rx).lines();
            for code in ["202\n", "200\n"] {
                let got = lines.next_line().await.unwrap().unwrap();
                assert!(got.starts_with("{\"id\":"));
                broker_tx.write_all(code.as_bytes()).await.unwrap();
                broker_tx.flush().await.unwrap();
            }
            drop(broker_tx);
        });

        let (reply1_tx, reply1_rx) = oneshot::channel();
        tx.send(("{\"id\":1}\n".into(), reply1_tx)).await.unwrap();
        assert_eq!(reply1_rx.await.unwrap(), StatusCode::ACCEPTED);

        let (reply2_tx, reply2_rx) = oneshot::channel();
        tx.send(("{\"id\":2}\n".into(), reply2_tx)).await.unwrap();
        assert_eq!(reply2_rx.await.unwrap(), StatusCode::OK);

        drop(tx);
        broker.await.unwrap();
        task.await.unwrap().unwrap();
    }
}
