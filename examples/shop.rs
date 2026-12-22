//! A program that names its own steps. Create a system on the first page, then:
//!
//!     ARCHITURA_URL=http://localhost:4780/s/my-shop cargo run --example shop

use architura::client;
use std::thread::sleep;
use std::time::Duration;

fn order(n: u32) -> Result<&'static str, String> {
    client::request("shop", "POST /orders", None).try_run(|| {
        client::step("database", "Read cart").kind("db").run(|| sleep(Duration::from_millis(8)));
        client::step("payments", "Charge card").kind("http").try_run(|| {
            // client::header() is the traceparent to send along with a real call
            sleep(Duration::from_millis(30));
            if n % 5 == 4 { Err("card declined".to_string()) } else { Ok(()) }
        })?;
        client::step("database", "Save order").kind("db").run(|| sleep(Duration::from_millis(12)));
        Ok("ordered")
    })
}

fn main() {
    for n in 0..5 {
        println!("{:?}", order(n));
    }
    client::flush();
}
