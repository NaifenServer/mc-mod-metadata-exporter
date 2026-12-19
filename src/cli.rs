use std::path::PathBuf;
use std::process;

fn print_usage(program: &str) {
    eprintln!("Usage: {program} [-config <path>]");
}

fn flag_error(program: &str, message: &str) -> ! {
    eprintln!("{message}");
    print_usage(program);
    process::exit(1);
}

pub(crate) fn config_path_from_env() -> PathBuf {
    let mut args = std::env::args_os();
    let program = args
        .next()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mc-mod-metadata-exporter".to_string());

    let mut config = PathBuf::from("exporter.json");
    while let Some(arg_os) = args.next() {
        let arg = arg_os.to_string_lossy();
        if arg == "--" || arg == "-" || !arg.starts_with('-') {
            break;
        }
        let body = arg.strip_prefix("--").unwrap_or(&arg[1..]);
        let (name, value) = match body.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (body, None),
        };
        match name {
            "config" => {
                config = match value {
                    Some(v) => PathBuf::from(v),
                    None => args
                        .next()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| flag_error(&program, "missing value for -config")),
                };
            }
            "h" | "help" => {
                print_usage(&program);
                process::exit(0);
            }
            _ => flag_error(&program, &format!("unknown flag: {arg}")),
        }
    }
    config
}
