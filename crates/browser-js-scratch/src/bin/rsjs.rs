//! `rsjs` — small CLI driver for the scratch JavaScript engine.
//!
//! Usage:
//!   rsjs <file.js>      run a script file
//!   rsjs -e '<code>'    evaluate an expression or script
//!   rsjs -              read a script from stdin

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::io::{self, Read};
use std::process::ExitCode;

use browser_js_scratch::{Runtime, Value};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let (source, filename) = match args.as_slice() {
        [flag, code] if flag == "-e" => (code.clone(), "<eval>".to_string()),
        [flag] if flag == "-" => {
            let mut buffer = String::new();
            if let Err(error) = io::stdin().read_to_string(&mut buffer) {
                eprintln!("rsjs: failed to read stdin: {error}");
                return ExitCode::FAILURE;
            }
            (buffer, "<stdin>".to_string())
        }
        [path] => match fs::read_to_string(path) {
            Ok(source) => (source, path.clone()),
            Err(error) => {
                eprintln!("rsjs: failed to read {path}: {error}");
                return ExitCode::FAILURE;
            }
        },
        _ => {
            eprintln!("usage: rsjs <file.js> | rsjs -e '<code>' | rsjs -");
            return ExitCode::from(2);
        }
    };

    let mut runtime = Runtime::new();
    runtime.set_print(|line| println!("{line}"));
    match runtime.eval(&source, &filename) {
        Ok(value) => {
            if let Err(error) = runtime.drain_microtasks() {
                eprintln!("rsjs: {error}");
                return ExitCode::FAILURE;
            }
            if !matches!(value, Value::Undefined) {
                match runtime.to_string(&value) {
                    Ok(text) => println!("{text}"),
                    Err(error) => {
                        eprintln!("rsjs: {error}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("rsjs: {error}");
            ExitCode::FAILURE
        }
    }
}
