//! Command-line interface for Montage.

fn main() {
    env_logger::init();
    println!("montage-cli {}", env!("CARGO_PKG_VERSION"));
}
