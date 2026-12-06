use browser_chat_protocol::{
    self as wire, ErrorCode, Hello, IO_TIMEOUT, Operation, Output, READ_TIMEOUT, ServiceMessage,
    VERSION,
};
use std::{env, process::ExitCode};
use tokio::{net::UnixStream, time::timeout};

async fn request(operation: Operation) -> Result<Output, ErrorCode> {
    let path = wire::socket_path().map_err(|_| ErrorCode::ServiceUnavailable)?;
    let mut socket = timeout(IO_TIMEOUT, UnixStream::connect(path))
        .await
        .map_err(|_| ErrorCode::ServiceUnavailable)?
        .map_err(|_| ErrorCode::ServiceUnavailable)?;
    timeout(
        IO_TIMEOUT,
        wire::write(
            &mut socket,
            &Hello::Client {
                version: VERSION,
                operation,
            },
        ),
    )
    .await
    .map_err(|_| ErrorCode::Timeout)?
    .map_err(|_| ErrorCode::ServiceUnavailable)?;
    let message = timeout(READ_TIMEOUT + IO_TIMEOUT, wire::read(&mut socket))
        .await
        .map_err(|_| ErrorCode::Timeout)?
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidData {
                ErrorCode::Protocol
            } else {
                ErrorCode::ServiceUnavailable
            }
        })?;
    match (message, operation) {
        (
            ServiceMessage::Reply {
                output: output @ Output::Error { .. },
            },
            _,
        )
        | (
            ServiceMessage::Reply {
                output: output @ Output::Status { .. },
            },
            Operation::Status,
        )
        | (
            ServiceMessage::Reply {
                output: output @ Output::Page(_),
            },
            Operation::Text | Operation::Selection,
        ) => Ok(output),
        _ => Err(ErrorCode::Protocol),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let args: Vec<_> = args.iter().map(|arg| arg.to_str()).collect();
    let output = match args.as_slice() {
        [Some("status")] => request(Operation::Status).await,
        [Some("page"), Some("text")] => request(Operation::Text).await,
        [Some("page"), Some("selection")] => request(Operation::Selection).await,
        _ => Err(ErrorCode::Usage),
    }
    .unwrap_or_else(Output::error);
    println!(
        "{}",
        serde_json::to_string(&output).expect("serialize CLI output")
    );
    if matches!(output, Output::Error { .. }) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
