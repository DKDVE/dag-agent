//! Sends an HTTP request, which the sandbox denies. Any input but `send` is
//! returned unchanged, so a test can tell loading the tool from the request.

use wasip2::http::outgoing_handler::handle;
use wasip2::http::types::{http_error_code, Fields, OutgoingRequest, Scheme};
use wasip2::io::streams::StreamError;

wit_bindgen::generate!({ path: "../wit", world: "tool" });

struct Tool;

impl Guest for Tool {
    fn run(input: String) -> Result<String, String> {
        if input != "send" {
            return Ok(input);
        }
        let request = OutgoingRequest::new(Fields::new());
        let _ = request.set_scheme(Some(&Scheme::Http));
        let _ = request.set_authority(Some("127.0.0.1:9"));
        let response = handle(request, None).map_err(|error| error.to_string())?;
        response.subscribe().block();
        let Some(Ok(Ok(response))) = response.get() else {
            return Err("no response".into());
        };
        let body = response.consume().map_err(|()| "no body")?;
        let stream = body.stream().map_err(|()| "no stream")?;
        match stream.blocking_read(1024) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            // This function makes the tool import `wasi:io/error`'s type a
            // second time, under the name `io-error`.
            Err(StreamError::LastOperationFailed(error)) => {
                Err(format!("{:?}", http_error_code(&error)))
            }
            Err(StreamError::Closed) => Ok(String::new()),
        }
    }
}

export!(Tool);
