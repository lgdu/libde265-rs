// SPDX-License-Identifier: LGPL-3.0-or-later
#![forbid(unsafe_code)]

use de265_core::{
    nal::{InputTag, NalParser},
    video::Decoder,
};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    process::ExitCode,
};

const USAGE: &str = "Usage: de265-decode [--threads N] [--frame-threads 1|2] [--accel auto|scalar|sse41|avx2|neon] [--check-hash | --conceal | --suppress-faulty] [--strict-headers] [--allow-resolution-change] [--trace] [--chunk-size N] FILE\nRead Annex B HEVC from FILE or - and write planar Y or Y/Cb/Cr (8 bits or little-endian 16-bit words) in display order.\n-t, --threads N uses 0 (serial, default) to 32 workers.\n--frame-threads 2 adds one coordinator for independent pictures (default 1).\n--trace prints picture order counts and first-slice L0/L1 references to stderr.\n--allow-resolution-change reports each new size and its zero-based frame number on stderr.\n--strict-headers rejects leading junk, forbidden header bits and truncated headers.\n--check-hash requires a matching suffix SEI for every picture.\n--conceal substitutes missing references and discards incomplete pictures.\n--suppress-faulty also hides pictures affected by recovery.";

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let mut path = None;
    let mut chunk = 40960;
    let mut resize = false;
    let mut trace = false;
    let mut threads = None;
    let mut accel = None;
    let mut frame_threads = None;
    let mut strict_headers = false;
    let mut verify = false;
    let mut recover = false;
    let mut suppress = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--allow-resolution-change") => resize = true,
            Some("--accel") if accel.is_none() => {
                accel = Some(
                    args.next()
                        .and_then(|a| a.to_str()?.parse().ok())
                        .ok_or(USAGE)?,
                );
            }
            Some("--frame-threads") if frame_threads.is_none() => {
                frame_threads = Some(match args.next().as_deref().and_then(|a| a.to_str()) {
                    Some("1") => false,
                    Some("2") => true,
                    _ => return Err(USAGE.into()),
                });
            }
            Some("--threads" | "-t") if threads.is_none() => {
                threads = Some(
                    args.next()
                        .and_then(|a| a.to_str()?.parse::<usize>().ok())
                        .filter(|&n| n <= 32)
                        .ok_or(USAGE)?,
                );
            }
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("--strict-headers") => strict_headers = true,
            Some("--check-hash") if !recover => verify = true,
            Some("--conceal") if !verify => recover = true,
            Some("--suppress-faulty") if !verify => {
                recover = true;
                suppress = true;
            }
            Some("--trace") => trace = true,
            Some("--chunk-size") => {
                chunk = args
                    .next()
                    .and_then(|a| a.to_str()?.parse().ok())
                    .filter(|n| (1..=16777216).contains(n))
                    .ok_or(USAGE)?
            }
            Some(s) if s != "-" && s.starts_with('-') => return Err(USAGE.into()),
            _ if path.is_none() => path = Some(arg),
            _ => return Err(USAGE.into()),
        }
    }
    let path = path.ok_or(USAGE)?;
    let mut input: Box<dyn Read> = if path == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(path)?)
    };
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut parser = NalParser::default();
    parser.set_strict_headers(strict_headers);
    let mut decoder = if verify {
        Decoder::verified()
    } else if recover {
        Decoder::recovering()
    } else {
        Decoder::default()
    };
    decoder.set_suppress_faulty_pictures(suppress);
    decoder.set_acceleration(accel.unwrap_or_default());
    decoder.set_worker_threads(threads.unwrap_or(0))?;
    let lookahead = frame_threads.unwrap_or(false) && !recover;
    let mut data = vec![0; chunk];
    let mut size = None;
    let mut pictures = 0;
    let mut frames = 0;
    let mut drain = |decoder: &mut Decoder| -> Result<(), Box<dyn std::error::Error>> {
        while let Some(warning) = decoder.pop_warning() {
            eprintln!("de265-decode: warning: {warning:?}");
        }
        while let Some(out) = decoder.pop() {
            if out.faulty {
                eprintln!("de265-decode: recovered picture POC {}", out.poc);
            }
            let f = out.frame;
            let current = (f.width, f.height, f.format);
            if size != Some(current) {
                if size.is_some_and(|s| !resize || s.2 != f.format) {
                    return Err("picture dimensions or bit depth changed".into());
                }
                if resize {
                    eprintln!("frame={frames} {}x{} {}", f.width, f.height, f.format);
                } else {
                    eprintln!("{}x{} {}", f.width, f.height, f.format);
                }
                size = Some(current);
            }
            output.write_all(&f.data)?;
            decoder.recycle_output_buffer(f.data);
            frames += 1;
        }
        Ok(())
    };
    loop {
        let n = match input.read(&mut data) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            parser.flush()?;
        } else {
            parser.push_data(&data[..n], InputTag::default())?;
        }
        while let Some(front) = parser.peek(0) {
            let header = front.header()?;
            // Look across at most one suffix. Do not wait on unbounded
            // metadata or hold the final picture at end of input.
            let ahead = lookahead && header.is_sublayer_non_reference();
            let skip = usize::from(
                ahead
                    && parser
                        .peek(1)
                        .is_some_and(|u| u.header().is_ok_and(|h| h.unit_type == 40)),
            );
            if ahead && n != 0 && parser.peek(1 + skip).is_none() {
                break;
            }
            let unit = parser.pop().expect("front unit");
            let next = if ahead { parser.peek(skip) } else { None };
            let number = pictures + usize::from(header.is_vcl());
            if let Some(info) = decoder
                .push_with_lookahead(&unit, next)
                .map_err(|e| format!("picture {number}: {e}"))?
            {
                pictures += 1;
                if trace {
                    let [l0, l1] = info
                        .lists
                        .map(|v| v.iter().map(i32::to_string).collect::<Vec<_>>().join(","));
                    eprintln!("REF poc={} l0={l0} l1={l1}", info.poc);
                }
            }
            drain(&mut decoder)?;
        }
        if n == 0 {
            break;
        }
    }
    decoder.flush()?;
    drain(&mut decoder)?;
    output.flush()?;
    if frames == 0 {
        return Err("no pictures decoded".into());
    }
    eprintln!("frames={frames}");
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|v| v.kind() == io::ErrorKind::BrokenPipe) =>
        {
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("de265-decode: {e}");
            ExitCode::FAILURE
        }
    }
}
