// SPDX-License-Identifier: GPL-3.0-only

//! Connects to a VNC endpoint, waits for a real frame, echoes the clipboard,
//! and exits. Used by the hosted TigerVNC fixture.

use std::{env, process::ExitCode, time::Duration};

use termera_remote::{Event, Input, Provider, Session, SessionOptions, VncConfig};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(15);

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut arguments = env::args().skip(1);
    let (Some(port), Some(password)) = (arguments.next(), arguments.next()) else {
        eprintln!("usage: vnc-smoke PORT password");
        return ExitCode::from(2);
    };
    let Ok(port) = port.parse::<u16>() else {
        eprintln!("invalid port");
        return ExitCode::from(2);
    };
    let config = match VncConfig::new("127.0.0.1", port) {
        Ok(config) => config.with_password(password),
        Err(error) => {
            eprintln!("configuration: {error}");
            return ExitCode::from(2);
        }
    };
    let stop = CancellationToken::new();
    let mut session = match Session::start(
        Provider::Vnc(config),
        SessionOptions::default(),
        stop.clone(),
    ) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("start: {error}");
            return ExitCode::from(1);
        }
    };
    let frames = session.frames();
    let mut events = session.events();
    let frame = match timeout(TIMEOUT, frames.next()).await {
        Ok(Some(frame)) => frame,
        _ => {
            eprintln!("no frame");
            let _ = session.shutdown();
            return ExitCode::from(1);
        }
    };
    println!(
        "frame {}x{} sequence {}",
        frame.size().width(),
        frame.size().height(),
        frame.sequence()
    );
    let commands = session.commands();
    if commands
        .send(Input::Clipboard("termera-local-clipboard".into()))
        .is_err()
    {
        eprintln!("clipboard command rejected");
        let _ = session.shutdown();
        return ExitCode::from(1);
    }
    let echoed = timeout(TIMEOUT, async {
        loop {
            match events.recv().await {
                Ok(Event::Clipboard(text)) if text == "termera-remote-clipboard" => break true,
                Ok(_) => {}
                Err(_) => break false,
            }
        }
    })
    .await
    .unwrap_or(false);
    let _ = commands.send(Input::Release);
    let _ = session.shutdown();
    if echoed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
