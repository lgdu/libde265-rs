// SPDX-License-Identifier: LGPL-3.0-or-later
#![forbid(unsafe_code)]

use de265_core::{
    intra::{Filters, IntraDecoder},
    nal::{InputTag, NalParser},
};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    process::ExitCode,
};

const USAGE: &str = "\
Usage: de265-intra [--threads N] [--accel auto|scalar|sse41|avx2|neon] [--frames N | --all-intra] [--unfiltered | --no-sao | --check-hash] FILE
Read Annex B from FILE or - and write visible planar Y or Y/Cb/Cr (8 bits or little-endian 16-bit words) to stdout.
Default: decode the first picture. Only I pictures are supported.
  -t, --threads N  Use 0 (serial, default) to 32 workers
  --frames N    Require N consecutive I pictures at the start
  --all-intra   Extract all I pictures in input order, skipping P/B pictures
  --unfiltered  Output before deblocking and SAO
  --no-sao      Output after deblocking, before SAO
  --check-hash  Require and verify a suffix picture hash before writing each I picture";

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let mut path = None;
    let mut requested = None;
    let mut all_intra = false;
    let mut filters = Filters::All;
    let mut threads = None;
    let mut accel = None;
    let mut verify = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--accel") if accel.is_none() => {
                accel = Some(
                    args.next()
                        .and_then(|a| a.to_str()?.parse().ok())
                        .ok_or(USAGE)?,
                );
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
            Some("--all-intra") if requested.is_none() && !all_intra => all_intra = true,
            Some("--frames") if requested.is_none() && !all_intra => {
                requested = Some(
                    args.next()
                        .and_then(|a| a.to_str()?.parse::<usize>().ok())
                        .filter(|&n| n > 0)
                        .ok_or(USAGE)?,
                )
            }
            Some("--unfiltered") if !verify && filters == Filters::All => filters = Filters::None,
            Some("--no-sao") if !verify && filters == Filters::All => filters = Filters::Deblock,
            Some("--check-hash") if !verify && filters == Filters::All => verify = true,
            Some(s) if s != "-" && s.starts_with('-') => return Err(USAGE.into()),
            _ if path.is_none() => path = Some(arg),
            _ => return Err(USAGE.into()),
        }
    }
    let limit = requested.unwrap_or(1);
    let path = path.ok_or(USAGE)?;
    let mut input: Box<dyn Read> = if path == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(path)?)
    };
    let mut out = io::stdout().lock();
    let mut data = [0; 40960];
    let mut parser = NalParser::default();
    let mut decoder = if verify {
        IntraDecoder::verified()
    } else {
        IntraDecoder::new(filters)
    };
    decoder.set_acceleration(accel.unwrap_or_default());
    decoder.set_worker_threads(threads.unwrap_or(0))?;
    if all_intra {
        decoder = decoder.skip_inter();
    }
    let mut frames = 0;
    let mut size = None;
    loop {
        let n = input.read(&mut data)?;
        if n == 0 {
            parser.flush()?;
        } else {
            parser.push_data(&data[..n], InputTag::default())?;
        }
        while let Some(unit) = parser.pop() {
            if let Some(f) = decoder
                .push(&unit)
                .map_err(|e| format!("picture {}: {e}", frames + 1))?
            {
                if size.is_some_and(|s| s != (f.width, f.height, f.format)) {
                    return Err("picture dimensions or bit depth changed".into());
                }
                if size.is_none() {
                    eprintln!("{}x{} {} filters={filters:?}", f.width, f.height, f.format);
                    size = Some((f.width, f.height, f.format));
                }
                out.write_all(&f.data)?;
                frames += 1;
                if !all_intra && frames == limit {
                    return Ok(());
                }
            }
        }
        if n == 0 {
            decoder.finish()?;
            if all_intra && frames > 0 {
                return Ok(());
            }
            return Err(format!("expected {limit} pictures, decoded {frames}").into());
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|err| err.kind() == io::ErrorKind::BrokenPipe) =>
        {
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("de265-intra: {e}");
            ExitCode::FAILURE
        }
    }
}
