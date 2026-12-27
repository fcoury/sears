fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().peekable();
    let program = args.next();
    // Cargo prepends its subcommand when invoking an external plugin.
    args.next_if(|arg| arg == "sears");
    sears::run(program.into_iter().chain(args))
}
