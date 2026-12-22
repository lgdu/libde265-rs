// SPDX-License-Identifier: LGPL-3.0-or-later
//! Integration tests for the complete synthetic WPP stream in the public snapshot.
use de265_core::{
    nal::{InputTag, NalParser, NalUnit},
    params::{Chroma, HashKind, Metadata, ParameterSets, SliceType},
    video::Decoder,
};

const STREAM: &[u8] = include_bytes!("../../../tools/public/fixtures/motion-wpp.h265");

fn units(tag: InputTag) -> Vec<NalUnit> {
    let mut parser = NalParser::default();
    parser.set_strict_headers(true);
    parser.push_data(STREAM, tag).unwrap();
    parser.flush().unwrap();
    assert_eq!(parser.complete_units(), 153);
    let units = std::iter::from_fn(|| parser.pop()).collect();
    assert_eq!((parser.pending_units(), parser.pending_bytes()), (0, 0));
    units
}

#[test]
fn wpp_rows_and_picture_hashes() {
    let mut sets = ParameterSets::default();
    let mut counts = [0; 3];
    let mut hashes = 0;
    for unit in units(InputTag::default()) {
        match sets.inspect(&unit).unwrap() {
            Metadata::Slice(slice) => {
                assert!(slice.first && slice.pps.wpp && !slice.pps.tiles);
                assert_eq!(slice.address, 0);
                assert_eq!(slice.fields.sao, [true, true]);
                // Three offsets delimit the four independently started CTU rows.
                assert_eq!(slice.entries.len(), 3);
                for row in 0..4 {
                    assert!(!slice.substream(&unit, row).unwrap().is_empty());
                }
                counts[match slice.fields.kind {
                    SliceType::I => 0,
                    SliceType::P => 1,
                    SliceType::B => 2,
                }] += 1;
            }
            Metadata::Sei(messages) => {
                assert_eq!(unit.header().unwrap().unit_type, 40);
                assert_eq!(messages.len(), 1);
                let hash = messages[0].picture_hash.as_ref().unwrap();
                assert_eq!(hash.kind, HashKind::Md5);
                assert_eq!(hash.digests.len(), 3);
                hashes += 1;
            }
            Metadata::Vps(_) | Metadata::Sps(_) | Metadata::Pps(_) => {}
            Metadata::Other => panic!("unexpected NAL in WPP fixture"),
        }
    }
    assert_eq!(counts, [1, 16, 58]);
    assert_eq!(hashes, 75);
    let sps = sets.sps(0).unwrap();
    assert_eq!((sps.coded_width, sps.coded_height), (320, 240));
    assert_eq!((sps.width, sps.height), (316, 240));
    assert_eq!(sps.crop, [0, 4, 0, 0]);
    assert_eq!(
        (sps.chroma, sps.luma_depth, sps.chroma_depth),
        (Chroma::Yuv420, 8, 8)
    );
}

fn check_ready(decoder: &mut Decoder, tag: InputTag, displayed: &mut i32) {
    while let Some(out) = decoder.pop() {
        assert_eq!(out.poc, *displayed);
        assert_eq!(out.tag, tag);
        assert!(!out.faulty);
        assert_eq!(out.crop, [0, 4, 0, 0]);
        assert_eq!(out.frame.plane_dimensions(0), Some((316, 240)));
        for c in 1..=2 {
            assert_eq!(out.frame.plane_dimensions(c), Some((158, 120)));
        }
        assert_eq!(out.frame.data.len(), 113_760);
        *displayed += 1;
    }
}

#[test]
fn verified_display_order_and_worker_reset() {
    for workers in [0, 4] {
        let mut decoder = Decoder::verified();
        decoder.set_worker_threads(workers).unwrap();
        // Use distinct tags to detect any picture leaking across reset.
        for pts in [1, 2] {
            assert_eq!(decoder.worker_threads(), workers);
            let tag = InputTag {
                pts,
                user_data: workers,
            };
            let mut order = Vec::new();
            let mut displayed = 0;
            for unit in units(tag) {
                if let Some(info) = decoder.push(&unit).unwrap() {
                    order.push(info.poc);
                }
                check_ready(&mut decoder, tag, &mut displayed);
            }
            assert_eq!(order.len(), 75);
            assert_eq!(&order[..6], &[0, 4, 2, 1, 3, 10]);
            assert!(displayed < 75);
            decoder.flush().unwrap();
            check_ready(&mut decoder, tag, &mut displayed);
            assert_eq!(displayed, 75);
            assert_eq!(decoder.queued_pictures(), 0);
            assert!(decoder.pop_warning().is_none());
            decoder.reset();
            assert_eq!(decoder.queued_pictures(), 0);
        }
    }
}
