mod local;
mod service;

use browser_chat_protocol::{
    self as wire, BrowserReply, EXTENSION_ORIGIN, ErrorCode, Hello, IO_TIMEOUT, Output,
    ServiceMessage, VERSION,
};
use std::{env, io, process::ExitCode};
use tokio::{net::UnixStream, sync::mpsc, time::timeout};

async fn native_host() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    let Ok(Ok(mut stream)) = timeout(IO_TIMEOUT, UnixStream::connect(wire::socket_path()?)).await
    else {
        return wire::write_sync(
            &mut stdout,
            &ServiceMessage::Reply {
                output: Output::error(ErrorCode::ServiceUnavailable),
            },
        );
    };
    timeout(
        IO_TIMEOUT,
        wire::write(&mut stream, &Hello::Browser { version: VERSION }),
    )
    .await??;
    let first = timeout(IO_TIMEOUT, wire::read(&mut stream)).await??;
    wire::write_sync(&mut stdout, &first)?;
    if !matches!(first, ServiceMessage::Ready { version: VERSION }) {
        return Ok(());
    }

    // Chrome closes stdin when its port disconnects. If the socket dies first,
    // main exits the process instead of waiting for a blocked stdin reader.
    let (send, mut reads) = mpsc::channel::<BrowserReply>(4);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        while let Ok(message) = wire::read_sync(&mut stdin) {
            if send.blocking_send(message).is_err() {
                break;
            }
        }
    });

    let (mut reader, mut writer) = stream.split();
    let to_chrome = async {
        loop {
            let message: ServiceMessage = wire::read(&mut reader).await?;
            wire::write_sync(&mut stdout, &message)?;
        }
    };
    let from_chrome = async {
        while let Some(message) = reads.recv().await {
            timeout(IO_TIMEOUT, wire::write(&mut writer, &message)).await??;
        }
        Ok::<(), io::Error>(())
    };
    match tokio::select! { result = to_chrome => result, result = from_chrome => result } {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = match args.first().and_then(|arg| arg.to_str()) {
        Some(EXTENSION_ORIGIN) => native_host().await,
        Some("serve") if args.len() == 1 => service::serve().await,
        Some("install-native-host") if args.len() == 1 => local::configure_native_host(true),
        Some("uninstall-native-host") if args.len() == 1 => local::configure_native_host(false),
        Some("--help" | "-h") if args.len() == 1 => {
            println!("Usage: browser-chatd serve | install-native-host | uninstall-native-host");
            return ExitCode::SUCCESS;
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Usage: browser-chatd serve | install-native-host | uninstall-native-host",
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("browser-chatd: {error}");
            ExitCode::FAILURE
        }
    }
}
