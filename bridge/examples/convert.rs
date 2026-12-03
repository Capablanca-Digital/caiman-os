// Usage: cargo run -p caiman-bridge --example convert -- <in.qcow2> <out.raw>
use caiman_bridge::Qcow2Reader;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: convert <in.qcow2> <out.raw>");
        std::process::exit(2);
    }
    let mut reader = match Qcow2Reader::open(&args[1]) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{}: {e}", args[1]);
            std::process::exit(1);
        }
    };
    match reader.convert_to_raw(&args[2]) {
        Ok(s) => println!("{} bytes of disk, {} written, {} image(s) in the chain", s.virtual_size, s.written, reader.chain_len()),
        Err(e) => {
            eprintln!("{}: {e}", args[1]);
            std::process::exit(1);
        }
    }
}
