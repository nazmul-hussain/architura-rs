//! An adapter in Rust, for logs in a format of their own: `[pay-17] charge took 82ms ok`
//! Every other line is left to Architura. Run it and open the address it prints.

use architura::{Adapter, Config, Line, Server, Step};

fn read(line: &Line) -> Option<Vec<Step>> {
    let (id, rest) = line.text.strip_prefix('[')?.split_once("] ")?;
    let (name, rest) = rest.split_once(" took ")?;
    let (ms, result) = rest.split_once("ms ")?;
    let mut step = Step::new(id, "payments", name).kind("job").at(line.ts).ms(ms.parse().ok()?);
    if result != "ok" {
        step = step.error(result);
    }
    Some(vec![step])
}

fn main() -> Result<(), String> {
    let server = Server::start(4780, None)?;
    let system = server.add("Payments", Config::default().with_adapter(Adapter::code(read)))?;
    system.line("[pay-17] charge took 82ms ok", "payments");
    system.line("[pay-18] charge took 1900ms refused", "payments");
    println!("{}/s/{}/", server.url(), system.id);
    loop {
        std::thread::park();
    }
}
