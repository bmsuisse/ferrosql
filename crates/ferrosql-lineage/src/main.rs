#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.into_os_string().into_string().ok());
    let mcp_command = exe.into_iter().collect();
    if let Err(err) = ferrosql_lineage::run(std::env::args().skip(1), mcp_command) {
        eprintln!("{err}");
        std::process::exit(2);
    }
}
