// SPDX-License-Identifier: LGPL-3.0-or-later
#![forbid(unsafe_code)]

use de265_core::ctu::{FirstCtuPrefix, SaoMode};
use de265_core::nal::{InputTag, NalParser};
use de265_core::params::{Metadata, ParameterSets, SliceType};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    process::ExitCode,
};

const USAGE: &str = "Usage: de265-inspect [--chunk-size BYTES] [--list] [--first-ctu] FILE\n\
Read an HEVC Annex B stream. Use - for stdin. Use --list for headers and --first-ctu for SAO and the first block size.";

fn inspect(
    mut input: impl Read,
    chunk: usize,
    list: bool,
    first_ctu: bool,
    mut out: impl Write,
) -> io::Result<()> {
    let mut buf = vec![0; chunk];
    let mut parser = NalParser::default();
    let mut params = ParameterSets::default();
    let mut offset = 0u64;
    let mut units = 0usize;
    let (mut i, mut p, mut b) = (0usize, 0usize, 0usize);
    loop {
        let size = match input.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        let pushed = if size == 0 {
            parser.flush()
        } else {
            parser.push_data(&buf[..size], InputTag::default())
        };
        pushed.map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("input block at byte {offset}: {e}"),
            )
        })?;
        offset += size as u64;
        while let Some(nal) = parser.pop() {
            units += 1;
            let invalid =
                |e| io::Error::new(io::ErrorKind::InvalidData, format!("NAL {units}: {e}"));
            if list {
                let header = nal.header().map_err(invalid)?;
                writeln!(
                    out,
                    "#{units} {} layer={} tid={} rbsp={} skipped={}",
                    header.name(),
                    header.layer_id,
                    header.temporal_id,
                    nal.rbsp().len(),
                    nal.skipped_positions().len()
                )?;
            }
            match params.inspect(&nal).map_err(invalid)? {
                Metadata::Vps(v) => writeln!(
                    out,
                    "VPS {} layers={} sublayers={}",
                    v.id, v.max_layers, v.max_sub_layers
                )?,
                Metadata::Sps(s) => {
                    writeln!(
                        out,
                        "SPS {} coded={}x{} visible={}x{} chroma={} depth={}/{} profile={} level_idc={}",
                        s.id, s.coded_width, s.coded_height, s.width, s.height, s.chroma.label(),
                        s.luma_depth, s.chroma_depth, s.profile.general.idc, s.profile.level_idc
                    )?;
                    if list {
                        writeln!(out, "BLOCKS ctb={} min_cb={} min_tb={} max_tb={} amp={} sao={} rps={} tmvp={} smoothing={}",
                            1<<s.log2_ctb,1<<s.log2_min_cb,1<<s.log2_min_tb,1<<s.log2_max_tb,
                            u8::from(s.amp),u8::from(s.sao),s.short_term_sets.len(),u8::from(s.temporal_mvp),u8::from(s.strong_intra_smoothing))?;
                        if let Some(v) = &s.vui {
                            let (x, y) = v.sar.unwrap_or_default();
                            write!(
                                out,
                                "VUI sar={x}:{y} full={} primaries={} transfer={} matrix={}",
                                u8::from(v.full_range),
                                v.colour_primaries,
                                v.transfer_characteristics,
                                v.matrix_coefficients
                            )?;
                            if let Some(t) = v.timing {
                                write!(out, " tick={} scale={}", t.units_in_tick, t.time_scale)?;
                            }
                            writeln!(out)?;
                        }
                    }
                }
                Metadata::Pps(pic) => {
                    writeln!(
                        out,
                        "PPS {} sps={} wpp={} tiles={}",
                        pic.id, pic.sps.id, pic.wpp, pic.tiles
                    )?;
                    if list {
                        writeln!(out,"PRED init_qp={} sign={} weighted={} bipred={} cabac_init_present={} l0={} l1={} merge={}",
                            pic.init_qp,u8::from(pic.sign_data_hiding),u8::from(pic.weighted_pred),u8::from(pic.weighted_bipred),
                            u8::from(pic.cabac_init_present),pic.default_active[0],pic.default_active[1],pic.log2_parallel_merge)?;
                    }
                }
                Metadata::Slice(slice) => {
                    let f = &slice.fields;
                    if list {
                        write!(out,"SLICE type={:?} pps={} addr={} dependent={} poc={} qp={} delta={} init={} sao_y={} sao_c={} deblock_off={} refs={} header_bytes={} entries={}",
                            f.kind,slice.pps.id,slice.address,u8::from(slice.dependent),f.poc_lsb,f.qp,f.qp_delta,f.init_type,
                            u8::from(f.sao[0]),u8::from(f.sao[1]),u8::from(f.deblocking.disabled),f.refs.used_count(),slice.header_bytes,slice.entries.len())?;
                        if let Some(inter) = &f.inter {
                            write!(
                                out,
                                " l0={} l1={} swap={} merge={}",
                                inter.active[0],
                                inter.active[1],
                                u8::from(inter.cabac_init),
                                inter.max_merge_candidates
                            )?;
                        }
                        for (idx, entry) in slice.entries.iter().enumerate() {
                            write!(out, " ep{idx}={} rbsp{idx}={}", entry.escaped, entry.rbsp)?;
                        }
                        writeln!(out)?;
                    }
                    if slice.first {
                        if first_ctu {
                            let start = FirstCtuPrefix::read(&nal, &slice).map_err(invalid)?;
                            write!(
                                out,
                                "CTU first_cb={} read={}",
                                start.first_cb_size, start.registers.bytes_read
                            )?;
                            for (name, plane) in ["y", "cb", "cr"].into_iter().zip(start.sao) {
                                let (kind, pos) = match plane.mode {
                                    SaoMode::Off => (0, 0),
                                    SaoMode::Band(pos) => (1, pos),
                                    SaoMode::Edge(class) => (2, class),
                                };
                                let [a, b, c, d] = plane.offsets;
                                write!(out, " {name}={kind},{pos},{a},{b},{c},{d}")?;
                            }
                            writeln!(out)?;
                        }
                        match f.kind {
                            SliceType::B => b += 1,
                            SliceType::P => p += 1,
                            SliceType::I => i += 1,
                        }
                    }
                }
                Metadata::Sei(messages) if list => {
                    for msg in messages {
                        write!(
                            out,
                            "SEI type={} size={}",
                            msg.payload_type, msg.payload_size
                        )?;
                        if let Some(hash) = msg.picture_hash {
                            write!(out, " hash={:?} planes={}", hash.kind, hash.digests.len())?;
                        }
                        writeln!(out)?;
                    }
                }
                _ => {}
            }
        }
        if size == 0 {
            break;
        }
    }
    if units == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no complete Annex B NAL units",
        ));
    }
    writeln!(
        out,
        "bytes={offset} nals={units} picture_starts={} I={i} P={p} B={b}",
        i + p + b
    )
}

fn run() -> io::Result<()> {
    let mut chunk = 40960;
    let mut list = false;
    let mut first_ctu = false;
    let mut path = None;
    let mut args = env::args_os().skip(1);
    let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return writeln!(io::stdout(), "{USAGE}"),
            Some("--list") => list = true,
            Some("--first-ctu") => first_ctu = true,
            Some("--chunk-size") => {
                chunk = args
                    .next()
                    .and_then(|n| n.to_str()?.parse::<usize>().ok())
                    .filter(|n| (1..=16 * 1024 * 1024).contains(n))
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "chunk size must be 1..=16777216 bytes",
                        )
                    })?;
            }
            Some(s) if s.starts_with('-') && s != "-" => return Err(usage()),
            _ if path.is_none() => path = Some(arg),
            _ => return Err(usage()),
        }
    }
    let path = path.ok_or_else(usage)?;
    let out = io::stdout().lock();
    if path == "-" {
        inspect(io::stdin().lock(), chunk, list, first_ctu, out)
    } else {
        inspect(File::open(path)?, chunk, list, first_ctu, out)
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("de265-inspect: {e}");
            ExitCode::FAILURE
        }
    }
}
