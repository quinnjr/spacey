// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Spacey - A JavaScript engine inspired by SpiderMonkey, written in Rust
//!
//! This is the main entry point for the spacey CLI/REPL.
//!
//! ## Features
//!
//! - Interactive REPL with syntax highlighting and history
//! - Async file execution with tokio
//! - Parallel compilation support

mod repl;
mod test262;

// `cargo-husky` installs the git hooks from its build script and nothing
// calls it, so it is named here, or cargo's `unused_dependencies` lint
// flags it in every test build.
#[cfg(test)]
use cargo_husky as _;

use owo_colors::OwoColorize;
use spacey_satellite::AsyncEngine;
use std::env;
use std::path::Path;
use std::process::ExitCode;

/// Main entry point - uses tokio runtime for async operations.
#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();

    match args.len() {
        // No arguments - start REPL
        1 => run_repl(),

        // File argument or flags
        _ => {
            let arg = &args[1];

            match arg.as_str() {
                "-h" | "--help" => {
                    print_help();
                    ExitCode::SUCCESS
                }
                "-v" | "--version" => {
                    print_version();
                    ExitCode::SUCCESS
                }
                "-e" | "--eval" => {
                    if args.len() < 3 {
                        eprintln!(
                            "{}: {} requires an argument",
                            "Error".red().bold(),
                            arg.cyan()
                        );
                        ExitCode::FAILURE
                    } else {
                        run_eval(&args[2]).await
                    }
                }
                "--test262" => run_test262(args[2..].to_vec()).await,
                "-m" | "--module" => match args.get(2) {
                    Some(path) => run_file(path, true).await,
                    None => {
                        eprintln!("{}: {} requires a file", "Error".red().bold(), arg.cyan());
                        ExitCode::FAILURE
                    }
                },
                _ if arg.starts_with('-') => {
                    eprintln!("{}: unknown option '{}'", "Error".red().bold(), arg.cyan());
                    eprintln!("Use {} for usage information", "--help".cyan());
                    ExitCode::FAILURE
                }
                _ => run_file(arg, false).await,
            }
        }
    }
}

/// Start the interactive REPL
fn run_repl() -> ExitCode {
    match repl::Repl::new() {
        Ok(mut repl) => {
            if let Err(e) = repl.run() {
                eprintln!("{}: {:?}", "REPL Error".red().bold(), e);
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!(
                "{}: Failed to initialize REPL: {:?}",
                "Error".red().bold(),
                e
            );
            ExitCode::FAILURE
        }
    }
}

/// Execute a JavaScript file asynchronously: as a module when `module` is
/// set or its name ends in `.mjs`, with imports loaded relative to it.
async fn run_file(path: &str, module: bool) -> ExitCode {
    let path = Path::new(path);

    if !path.exists() {
        eprintln!(
            "{}: file not found '{}'",
            "Error".red().bold(),
            path.display().cyan()
        );
        return ExitCode::FAILURE;
    }

    // A rejection nobody handled fails the run, as an uncaught exception does.
    let engine = AsyncEngine::with_setup(|e| e.set_unhandled_rejection_errors(true));

    let result = if module {
        engine.eval_file_module(path).await
    } else {
        engine.eval_file(path).await
    };
    match result {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", e);
            ExitCode::FAILURE
        }
    }
}

/// Run Test262 tests (see [`test262`]). The runner keeps every core busy
/// with its own threads, so it runs off the async executor.
async fn run_test262(args: Vec<String>) -> ExitCode {
    let run = tokio::task::spawn_blocking(move || test262::main(&args)).await;
    match run {
        Ok(Ok(true)) => ExitCode::SUCCESS,
        Ok(Ok(false)) => ExitCode::FAILURE,
        Ok(Err(message)) => {
            eprintln!("{}: {}", "Error".red().bold(), message);
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{}: test262 runner failed: {}", "Error".red().bold(), e);
            ExitCode::FAILURE
        }
    }
}

/// Evaluate JavaScript code from command line asynchronously.
async fn run_eval(code: &str) -> ExitCode {
    let engine = AsyncEngine::with_setup(|e| e.set_unhandled_rejection_errors(true));

    match engine.eval(code).await {
        Ok(value) => {
            if !value.is_undefined() {
                println!("{}", value);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}", e);
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    let version = env!("CARGO_PKG_VERSION");

    println!(
        "{}",
        r#"
   ____
  / ___| _ __   __ _  ___ ___ _   _
  \___ \| '_ \ / _` |/ __/ _ \ | | |
   ___) | |_) | (_| | (_|  __/ |_| |
  |____/| .__/ \__,_|\___\___|\__, |
        |_|                   |___/
"#
        .bright_cyan()
        .bold()
    );

    println!(
        "  {} v{}\n",
        "Spacey JavaScript Engine".white().bold(),
        version.yellow()
    );

    println!("{}", "USAGE:".white().bold());
    println!("    {} [OPTIONS] [FILE]", "spacey".green());
    println!();

    println!("{}", "OPTIONS:".white().bold());
    println!("    {:20} Print this help message", "-h, --help".cyan());
    println!(
        "    {:20} Print version information",
        "-v, --version".cyan()
    );
    println!(
        "    {:20} Evaluate JavaScript code",
        "-e, --eval <CODE>".cyan()
    );
    println!(
        "    {:20} Run FILE as a module (also any .mjs file)",
        "-m, --module <FILE>".cyan()
    );
    println!(
        "    {:20} Run Test262 tests (see below)",
        "--test262 <PATH>...".cyan()
    );
    println!();

    println!("{}", "TEST262 OPTIONS:".white().bold());
    println!("    {:20} Only tests written against ES5", "--es5".cyan());
    println!(
        "    {:20} Only tests of ES2015 features (and async functions)",
        "--es2015".cyan()
    );
    println!(
        "    {:20} Worker threads (default: one per core)",
        "-j, --jobs <N>".cyan()
    );
    println!(
        "    {:20} Seconds before a test is interrupted (default: 10)",
        "--timeout <SECS>".cyan()
    );
    println!(
        "    {:20} Write the failing tests to FILE",
        "--failures <FILE>".cyan()
    );
    println!(
        "    {:20} Fail only on failures not listed in FILE",
        "--expect <FILE>".cyan()
    );
    println!("    {:20} Do not print each failure", "-q, --quiet".cyan());
    println!();

    println!("{}", "ARGUMENTS:".white().bold());
    println!("    {:20} JavaScript file to execute", "[FILE]".cyan());
    println!();

    println!("{}", "EXAMPLES:".white().bold());
    println!(
        "    {}                       # Start interactive REPL",
        "spacey".green()
    );
    println!(
        "    {} {}           # Execute a file",
        "spacey".green(),
        "script.js".dimmed()
    );
    println!(
        "    {} {} {}  # Evaluate expression",
        "spacey".green(),
        "-e".cyan(),
        "\"1 + 2\"".dimmed()
    );
    println!();
}

fn print_version() {
    let version = env!("CARGO_PKG_VERSION");
    println!("{} {}", "spacey".bright_cyan().bold(), version.yellow());
}
