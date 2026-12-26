// Rust changes SIGPIPE to SIG_IGN before main. Query the inherited action
// from the executable's initializer, without changing it or opting library
// users into a process-wide constructor. ELF and Mach-O both call this
// before Rust startup. Only sigaction and an atomic store are used there.
#[used]
#[cfg_attr(
    target_vendor = "apple",
    unsafe(link_section = "__DATA,__mod_init_func")
)]
#[cfg_attr(not(target_vendor = "apple"), unsafe(link_section = ".init_array"))]
static SAVE_PIPE: extern "C" fn() = jsh::signal::save_inherited_pipe;

fn main() {
    // SAFETY: this is the fresh, single-threaded CLI. No background work
    // or environment mutation runs during its standalone startup probes.
    std::process::exit(unsafe { jsh::cli::process_entrypoint() });
}
