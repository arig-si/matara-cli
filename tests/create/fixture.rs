use std::{net::TcpListener, process::Command, thread};

use axum::{Router, body::Bytes, extract::Request, http::StatusCode, response::IntoResponse};
use serde_json::{Value, json};

pub fn server(
    handle: impl Fn(&str, &str, &[u8]) -> (StatusCode, Bytes) + Clone + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let app = Router::new().fallback(move |request: Request| {
                    let handle = handle.clone();
                    async move {
                        let (parts, body) = request.into_parts();
                        assert_eq!(parts.headers["authorization"], "Bearer test-token");
                        let body = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
                        let (status, body) =
                            handle(parts.method.as_str(), &parts.uri.to_string(), &body);
                        (status, [("content-type", "application/json")], body).into_response()
                    }
                });
                axum::serve(listener, app).await.unwrap();
            });
    });
    format!("http://{addr}")
}

pub fn matara(url: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_matara"));
    command
        .env_remove("MATARA_FLOOR")
        .args(["--url", url, "--token", "test-token", "wo"])
        .args(args);
    command
}

pub fn json_response(status: StatusCode, body: Value) -> (StatusCode, Bytes) {
    (status, body.to_string().into())
}

pub fn ok(data: Value) -> (StatusCode, Bytes) {
    json_response(StatusCode::OK, json!({"data": data}))
}
