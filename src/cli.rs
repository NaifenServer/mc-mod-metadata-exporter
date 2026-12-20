use std::path::PathBuf;
use std::process;

pub(crate) enum Command {
    Run { config: PathBuf },
    Update,
}

fn print_usage(program: &str) {
    eprintln!("Usage: {program} [-config <path>]");
    eprintln!("       {program} update");
}

fn flag_error(program: &str, message: &str) -> ! {
    eprintln!("{message}");
    print_usage(program);
    process::exit(1);
}

pub(crate) fn command_from_env() -> Command {
    let mut args = std::env::args_os();
    let program = args
        .next()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mc-mod-metadata-exporter".to_string());

    let mut config = PathBuf::from("exporter.json");
    let mut update = false;
    let mut options_done = false;

    while let Some(arg_os) = args.next() {
        let arg = arg_os.to_string_lossy();
        if !options_done && arg == "--" {
            options_done = true;
            continue;
        }
        if !options_done && arg != "-" && arg.starts_with('-') {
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
            continue;
        }
        if arg == "update" {
            if update {
                flag_error(&program, "duplicate command: update");
            }
            update = true;
            continue;
        }
        flag_error(&program, &format!("unknown command: {arg}"));
    }

    if update {
        Command::Update
    } else {
        Command::Run { config }
    }
}
