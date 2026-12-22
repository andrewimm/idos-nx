#![no_std]
#![no_main]

extern crate alloc;
extern crate idos_api;
extern crate idos_sdk;

use alloc::format;
use alloc::vec;

use idos_api::{
    io::{
        sync::{open_sync, write_sync},
        Handle,
    },
    syscall::net::create_tcp_handle,
};
use idos_sdk::exec;

const STDOUT: Handle = Handle::new(1);

#[no_mangle]
pub extern "C" fn main() {
    let port = parse_port();

    let listener = create_tcp_handle();
    if open_sync(listener, "0.0.0.0", port as u32).is_err() {
        let _ = write_sync(STDOUT, b"Failed to bind\n", 0);
        return;
    }
    let _ = write_sync(STDOUT, format!("Listening on port {}\n", port).as_bytes(), 0);

    exec::block_on(async {
        let mut connection_count: u32 = 0;
        loop {
            // A read on a listening socket resolves to the handle of the
            // next accepted connection.
            let (accepted, _) = exec::read(listener, vec![0u8; 4], 0).await;
            let Ok(connection) = accepted else {
                continue;
            };
            connection_count += 1;
            exec::spawn(serve(Handle::new(connection), connection_count));
        }
    });
}

async fn serve(connection: Handle, number: u32) {
    let _ = exec::read(connection, vec![0u8; 512], 0).await;
    let response = format!(
        "HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nConnection #{}\n",
        number,
    );
    let _ = exec::write(connection, response, 0).await;
    let _ = exec::close(connection).await;
}

fn parse_port() -> u16 {
    let mut args = idos_sdk::env::args();
    args.next(); // skip argv[0]
    match args.next() {
        Some(s) => {
            let mut result: u32 = 0;
            for b in s.as_bytes() {
                if *b < b'0' || *b > b'9' {
                    return 80;
                }
                result = result * 10 + (*b - b'0') as u32;
            }
            if result > 0 && result <= 65535 {
                result as u16
            } else {
                80
            }
        }
        None => 80,
    }
}
