//! The book pages against the code: the code they show runs as written there, and `docs/format.md`'s layouts and
//! tables are those of the module docs and of the blocks this crate writes.

use ww_tape::ItemNum;

use std::path::Path;
use ww_tape::TrackId;
use ww_tape::{ClockNum, TrackNum};

use ww_tape::chunk::{ChunkHead, Codec, ColumnKind, ColumnSpec};
use ww_tape::{
    Block, BlockId, BlockKind, BlockWriter, ChainOptions, ChainPiece, ClockTime, Definitions,
    Describe, EndMode, Magnitude, MemError, MemSink, OwnerId, PieceTapes, Ratio64, SeriesGrid,
    SessionTag, SyncPolicy, TapeWriter, WriteError,
};
use ww_tape_fs::FsError;

use crate::definitions::{CLOCK, clock, state, track};

/// The lines `docs/writing.md` includes (`definitions`), between the setup and the checks.
fn example(writer: &mut TapeWriter<MemSink>) -> Result<(), WriteError<MemError>> {
    let (Describe::Clock(clock), Describe::Track(temperature), Describe::Track(mode)) =
        (clock(CLOCK), track(1, CLOCK), state(2))
    else {
        unreachable!("clock() gives a clock, track() and state() tracks")
    };
    let (clock, temperature_track, mode_track) = (clock.spec(), temperature.spec(), mode.spec());
    let ticks = 1_000;
    let mode_bytes = b"mode: run".to_vec();
    let mut buf = [0u8; 128];
    let mut b = BlockWriter::new(
        &mut buf,
        BlockKind::Records,
        writer.next_id(),
        &[ClockNum::new(CLOCK)],
    )
    .unwrap();
    b.push(
        TrackNum::new(1),
        ClockTime::new(ClockNum::new(CLOCK), ticks),
        &[&21i16.to_le_bytes()],
    )
    .unwrap();
    let n = b.finish();
    let readings = buf[..n].to_vec();

    // --8<-- [start:definitions]
    let mut defs = Definitions::new();
    defs.define_clock(clock)?;
    defs.define_track(temperature_track)?; // track 1, the one the readings name
    let mode = defs.define_track(mode_track)?;
    writer.put(&defs, mode, ticks, &mode_bytes)?; // a state item, at its use
    writer.write_block(&defs, &readings)?; // the definitions it needs go first
    // --8<-- [end:definitions]
    Ok(())
}

#[test]
fn book_definitions_example() {
    let mut writer = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    example(&mut writer).unwrap();
    let tape = writer.sink().tape();
    writer.close().unwrap();
    let bytes = tape.to_vec().unwrap();
    let r = ww_tape::TapeReader::open(&bytes[..]).unwrap();
    let defs = r.definitions_at(0, u64::MAX).unwrap();
    assert!(defs.is_whole(), "every definition reads: {defs:?}");
}

/// The closed pieces of a chain of files.
type Pieces = Vec<ChainPiece<u64>>;

/// The lines `docs/pieces.md` includes (`one_file`), between the setup and the checks: the closed pieces of the
/// first session and those of the second.
fn one_file_example(
    path: &Path,
    owner: OwnerId,
    defs: &Definitions,
    head: &ChunkHead,
    columns: &[(ColumnSpec, &[u8])],
) -> Result<(Pieces, Pieces), WriteError<FsError>> {
    // --8<-- [start:one_file]
    let options = ChainOptions {
        tapes: PieceTapes::One,
        ..ChainOptions::default()
    };
    let mut chain = ww_tape_fs::chain::create(path, owner, 0, &[], options.clone())?;
    chain.write_chunk(defs, head, columns)?;
    let first = chain.close()?;
    // opened again: written on after the close
    let (mut chain, _) = ww_tape_fs::chain::resume(path, owner, 0, options)?;
    chain.write_chunk(defs, head, columns)?;
    let second = chain.close()?;
    // --8<-- [end:one_file]
    Ok((first, second))
}

#[test]
fn book_one_file_example() {
    let dir = crate::pieces::scratch("book_one_file");
    let path = dir.join("run.wwt");
    let (head, starts) = crate::pieces::chunk(0, 0);
    let (first, second) = one_file_example(
        &path,
        OwnerId([7; 32]),
        crate::definitions::base_defs(),
        &head,
        &crate::pieces::column(&starts),
    )
    .unwrap();
    assert_eq!((first.len(), second.len()), (1, 1));
    assert!(second[0].piece.len > first[0].piece.len);
    let bytes = std::fs::read(&path).unwrap();
    let r = ww_tape::TapeReader::open(&bytes[..]).unwrap();
    assert_eq!(r.pieces().len(), 1);
    let chain = r.chain().unwrap();
    assert!(chain.is_whole(), "{chain:?}");
    // the first close stays in the bytes, named by the second
    let closes = r.closes(0).unwrap();
    assert_eq!(closes.len(), 2);
    assert_eq!(closes[0].1.hash, first[0].piece.hash);
    assert_eq!(closes[1].1.hash, second[0].piece.hash);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn read(path: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

/// The fenced blocks of a Markdown text, as (language, lines). A fence is a line of its own: a fence line that
/// carries text after its closing backticks fails, as it would run the block on into the prose.
fn fenced(text: &str, what: &str) -> Vec<(String, String)> {
    let mut blocks = Vec::new();
    let mut open: Option<(String, String)> = None;
    for (n, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        match open.take() {
            None => {
                if let Some(lang) = trimmed.strip_prefix("```") {
                    assert!(
                        !lang.contains('`'),
                        "{what}:{}: a fence line with more on it: {line}",
                        n + 1
                    );
                    open = Some((lang.trim().to_owned(), String::new()));
                }
            }
            Some((lang, mut body)) => {
                if trimmed.starts_with("```") {
                    assert_eq!(
                        trimmed,
                        "```",
                        "{what}:{}: a closing fence carries text",
                        n + 1
                    );
                    blocks.push((lang, body));
                } else {
                    body.push_str(line);
                    body.push('\n');
                    open = Some((lang, body));
                }
            }
        }
    }
    assert!(open.is_none(), "{what}: a fence is never closed");
    blocks
}

/// The module docs of every source file under `dir`, `//!` stripped, one after another.
fn module_docs(dir: &Path, out: &mut String) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            module_docs(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            for line in std::fs::read_to_string(&path).unwrap().lines() {
                if let Some(doc) = line.strip_prefix("//!") {
                    out.push_str(doc.strip_prefix(' ').unwrap_or(doc));
                    out.push('\n');
                }
            }
        }
    }
}

/// One row of a byte layout table of `docs/format.md`.
struct Row {
    offset: String,
    size: String,
    field: String,
    meaning: String,
}

/// A byte layout of `docs/format.md`: a table of offsets, sizes, fields and their meaning.
type Layout = Vec<Row>;

/// The cells of a Markdown table row, trimmed of spaces and backticks.
fn cells(row: &str) -> Vec<String> {
    row.trim_matches('|')
        .split('|')
        .map(|c| c.trim().trim_matches('`').to_owned())
        .collect()
}

/// The rows of every table of `docs/format.md` whose header row is `header`, as cells.
fn format_tables(header: &str) -> Vec<Vec<Vec<String>>> {
    let text = read("../docs/format.md");
    let mut tables = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line == header {
            lines.next();
            tables.push(
                lines
                    .by_ref()
                    .take_while(|l| l.starts_with('|'))
                    .map(cells)
                    .collect(),
            );
        }
    }
    tables
}

/// The byte layouts of `docs/format.md`: its tables of offsets.
fn format_layouts() -> Vec<Layout> {
    format_tables("| Offset | Size | Field | Meaning |")
        .into_iter()
        .map(|rows| {
            rows.into_iter()
                .map(|r| Row {
                    offset: r[0].clone(),
                    size: r[1].clone(),
                    field: r[2].clone(),
                    meaning: r[3..].join("|"),
                })
                .collect()
        })
        .collect()
}

/// The fenced blocks of the module docs under `ww_tape/src`, words joined by one space, a space on either end.
fn module_layouts() -> Vec<String> {
    let mut docs = String::new();
    module_docs(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../ww_tape/src"),
        &mut docs,
    );
    fenced(&docs, "module docs")
        .into_iter()
        .map(|(_, body)| {
            format!(
                " {} ",
                body.split_whitespace().collect::<Vec<_>>().join(" ")
            )
        })
        .collect()
}

/// Whether `size` names the bytes of one field: a number type or a byte count in brackets.
fn plain_size(size: &str) -> bool {
    matches!(size, "u8" | "u16" | "u32" | "u64" | "i64" | "u128")
        || (size.starts_with('[') && size.ends_with(']'))
}

/// Whether `block`, a layout of the module docs, holds every row of `layout` with an offset at that offset and in
/// order. A row of a plain size has that size there; a byte count `[N]` may read `N`, `N bytes` or `...` there.
fn module_layout_holds(block: &str, layout: &Layout) -> bool {
    let mut at = 0;
    for row in layout {
        if row.offset != "len-4" && row.offset.parse::<usize>().is_err() {
            continue;
        }
        let sizes = if plain_size(&row.size) {
            let n = row.size.trim_matches(['[', ']']);
            if row.size.starts_with('[') {
                vec![
                    format!(" {} ", row.size),
                    format!(" {n} "),
                    format!(" {n} bytes "),
                    " ... ".to_owned(),
                ]
            } else {
                vec![format!(" {} ", row.size)]
            }
        } else {
            vec![" ".to_owned()]
        };
        let found = sizes
            .iter()
            .filter_map(|s| block[at..].find(&format!(" {}{s}", row.offset)))
            .min();
        match found {
            Some(p) => at += p + 1,
            None => return false,
        }
    }
    true
}

/// Whether `block`, a layout of the module docs, names every field of a variable layout's `rows` in order; a row of
/// no encoding marks a repeated part and is left out.
fn module_fields_hold(block: &str, rows: &[Vec<String>]) -> bool {
    let mut at = 0;
    for row in rows.iter().filter(|r| !r[1].is_empty()) {
        match block[at..].find(&row[0]) {
            Some(p) => at += p + row[0].len(),
            None => return false,
        }
    }
    true
}

/// Every byte layout `docs/format.md` shows is one of the module docs: each table of offsets has its offsets and
/// sizes, in order, in one layout block there, and each table of a variable layout its fields.
#[test]
fn format_page_layouts_are_the_module_docs() {
    let blocks = module_layouts();
    let layouts = format_layouts();
    for layout in &layouts {
        assert!(
            blocks.iter().any(|b| module_layout_holds(b, layout)),
            "docs/format.md shows a layout that no layout of the module docs holds, from {:?}",
            layout[0].field
        );
    }
    assert!(
        layouts.len() >= 8,
        "the layouts of every block kind are on the page"
    );
    for rows in format_tables("| Field | Encoding | Meaning |") {
        assert!(
            blocks.iter().any(|b| module_fields_hold(b, &rows)),
            "docs/format.md shows fields that no layout of the module docs names, from {:?}",
            rows[0][0]
        );
    }
}

/// The layout of `docs/format.md` that has a field `name`; one layout only has it.
fn layout(name: &str) -> Layout {
    let mut found: Vec<Layout> = format_layouts()
        .into_iter()
        .filter(|l| l.iter().any(|r| r.field == name))
        .collect();
    assert_eq!(
        found.len(),
        1,
        "docs/format.md has one layout with a field {name:?}"
    );
    found.remove(0)
}

/// The row of `layout` at `offset` of `size` named `field`.
fn row<'a>(layout: &'a Layout, offset: &str, size: &str, field: &str) -> &'a Row {
    layout
        .iter()
        .find(|r| r.offset == offset && r.size == size && r.field == field)
        .unwrap_or_else(|| panic!("docs/format.md has a row {offset} {size} {field}"))
}

/// The offsets of the fields of `layout` named `name`.
fn offsets(layout: &Layout, name: &str) -> Vec<usize> {
    layout
        .iter()
        .filter(|r| r.field == name)
        .map(|r| r.offset.parse().unwrap())
        .collect()
}

/// The number at the field of `layout` named `name`, read from `bytes` at the page's offset and size.
fn field(layout: &Layout, bytes: &[u8], name: &str) -> u64 {
    let r = layout
        .iter()
        .find(|r| r.field == name)
        .unwrap_or_else(|| panic!("the layout has a field {name:?}"));
    let offset: usize = r.offset.parse().unwrap();
    let len = match r.size.as_str() {
        "u8" => 1,
        "u16" => 2,
        "u32" => 4,
        "u64" | "i64" => 8,
        other => other.trim_matches(['[', ']']).parse().unwrap(),
    };
    let mut le = [0u8; 8];
    le[..len].copy_from_slice(&bytes[offset..offset + len]);
    u64::from_le_bytes(le)
}

/// The header layout on the page, read from a records block `BlockWriter` wrote.
#[test]
fn format_page_header_offsets_read_a_block() {
    let header = layout("magic");
    let session = SessionTag::from_u32(0x5e55_10a7);
    let mut buf = [0u8; 128];
    let mut b = BlockWriter::new(
        &mut buf,
        BlockKind::Records,
        BlockId::new(session, 3),
        &[ClockNum::new(CLOCK)],
    )
    .unwrap();
    b.push(
        TrackNum::new(2),
        ClockTime::new(ClockNum::new(CLOCK), 1_000_000),
        &[b"ok"],
    )
    .unwrap();
    b.push(
        TrackNum::new(3),
        ClockTime::new(ClockNum::new(CLOCK), 1_000_250),
        &[&[0x9c]],
    )
    .unwrap();
    let n = b.finish();
    let bytes = &buf[..n];
    Block::read(bytes).unwrap();
    assert_eq!(
        field(&header, bytes, "magic").to_le_bytes()[..4],
        ww_tape::MAGIC
    );
    assert_eq!(
        field(&header, bytes, "version"),
        u64::from(ww_tape::VERSION)
    );
    assert_eq!(field(&header, bytes, "kind"), 1);
    assert_eq!(field(&header, bytes, "flags"), 0);
    assert_eq!(field(&header, bytes, "len"), n as u64);
    assert_eq!(field(&header, bytes, "records"), 2);
    assert_eq!(field(&header, bytes, "seq"), 3);
    assert_eq!(field(&header, bytes, "session tag"), 0x5e55_10a7);
    assert_eq!(field(&header, bytes, "head CRC"), 0, "0 in a records block");
}

/// The chunk head layout on the page, read from a series chunk `chunk::write_chunk` wrote.
#[test]
fn format_page_chunk_head_offsets_read_a_chunk() {
    let head_layout = layout("payload offset");
    let period = Ratio64::new(62_500, 3).unwrap();
    let grid = SeriesGrid::start(96, 5_000, Magnitude::pow10(-3));
    let (first_tick, last_tick) = grid.chunk_ticks(period, ItemNum::new(100), 4).unwrap();
    let head = ChunkHead {
        kind: BlockKind::Series,
        track_id: TrackId::new(0x1122_3344_5566_7788),
        track_number: TrackNum::new(9),
        first_item: ItemNum::new(100),
        count: 4,
        first_tick,
        last_tick,
        latest_end: last_tick,
        time_mode: 0,
        end_mode: EndMode::Absent,
        grid: Some(grid),
        tile: ww_tape::TileCoords::NONE,
        level: 0,
    };
    let samples: Vec<u8> = [1i16, 2, 3, 4]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let spec = ColumnSpec {
        kind: ColumnKind::Samples,
        codec: Codec::RAW,
        param: 0,
        len: samples.len(),
    };
    let mut buf = vec![0u8; ww_tape::chunk::chunk_len(&head, &[spec], 0)];
    let id = BlockId::new(SessionTag::from_u32(0xc0ffee), 7);
    let n = ww_tape::chunk::write_chunk(&mut buf, id, &head, &[(spec, &samples)], 0).unwrap();
    let bytes = &buf[..n];
    let chunk = Block::read(bytes).unwrap();
    let chunk = chunk.chunk().unwrap();
    assert_eq!(ChunkHead::read_head(bytes).unwrap(), head);
    let f = |name| field(&head_layout, bytes, name);
    assert_eq!(f("session tag"), 0xc0ffee);
    assert_eq!(f("payload offset"), chunk.payload_offset() as u64);
    assert_eq!(f("track number"), 9);
    assert_eq!(f("track id"), 0x1122_3344_5566_7788);
    assert_eq!(f("first item number"), 100);
    assert_eq!(f("first tick") as i64, first_tick);
    assert_eq!(f("last tick") as i64, last_tick);
    assert_eq!(f("latest end") as i64, last_tick);
    assert_eq!(f("segment shift"), 16);
    assert_eq!(f("columns n"), 1);
    assert_eq!(f("mode"), 0, "a series of no fixed axes");
    assert_eq!(f("end byte"), 0, "the cells as written");
    assert_eq!(f("grid index"), 96);
    assert_eq!(f("grid tick") as i64, 5_000);
    assert_eq!(f("scale length"), 2);
    let scale_at = offsets(&head_layout, "scale")[0];
    assert_eq!(bytes[scale_at..scale_at + 2], [0xfa, 0x00], "10⁻³ is fa 00");
    assert_eq!(
        bytes[scale_at + 2],
        ColumnKind::Samples.to_u8(),
        "no coordinates"
    );
    grid_chunk_places_its_coordinates(&head_layout, &head, scale_at + 2);
}

/// The chunk of tile (7, 3) of a grid of two fixed axes, else `head`: the mode byte says 2, the coordinates follow the
/// scale at `coords_at`.
fn grid_chunk_places_its_coordinates(head_layout: &Layout, head: &ChunkHead, coords_at: usize) {
    let tile = ww_tape::TileCoords::new(&[7, 3]).unwrap();
    let head = ChunkHead { tile, ..*head };
    let samples = [0u8; 8];
    let spec = ColumnSpec {
        kind: ColumnKind::Samples,
        codec: Codec::RAW,
        param: 0,
        len: samples.len(),
    };
    let mut buf = vec![0u8; ww_tape::chunk::chunk_len(&head, &[spec], 0)];
    let id = BlockId::new(SessionTag::from_u32(0xc0ffee), 8);
    let n = ww_tape::chunk::write_chunk(&mut buf, id, &head, &[(spec, &samples)], 0).unwrap();
    let bytes = &buf[..n];
    assert_eq!(ChunkHead::read_head(bytes).unwrap(), head);
    assert_eq!(field(head_layout, bytes, "mode"), 2);
    assert_eq!(bytes[coords_at..coords_at + 8], [7, 0, 0, 0, 3, 0, 0, 0]);
    assert_eq!(bytes[coords_at + 8], ColumnKind::Samples.to_u8());
}

/// The rows of the Markdown table whose header row starts with `header`, as cells.
fn table(page: &str, header: &str) -> Vec<Vec<String>> {
    let text = read(page);
    let mut lines = text.lines().skip_while(|l| !l.starts_with(header));
    assert!(lines.next().is_some(), "{page} has a table {header:?}");
    lines
        .skip(1)
        .take_while(|l| l.starts_with('|'))
        .map(cells)
        .collect()
}

/// The page's weather ensemble: its tiles per axis, their bits and the tile number of tile (7, 3, 2, 5), from
/// `TileLayout`.
#[test]
fn format_page_tile_number_is_the_layouts() {
    let page = read("../docs/format.md").replace('\n', " ");
    let l = ww_tape::TileLayout::new(&[(51, 1), (37, 1), (721, 180), (1440, 180)]).unwrap();
    let [a, b, c, d] = l.tiles() else {
        unreachable!("four axes")
    };
    let [wa, wb, wc, wd] = l.widths() else {
        unreachable!("four axes")
    };
    assert!(page.contains(&format!(
        "Its axes have {a}, {b}, {c} and {d} tiles, which take {wa}, {wb}, {wc} and {wd} bits, {} in all.",
        l.bits()
    )));
    let n = l
        .pack(&ww_tape::TileCoords::new(&[7, 3, 2, 5]).unwrap())
        .unwrap();
    let shifts = [u32::from(wb + wc + wd), u32::from(wc + wd), u32::from(*wd)];
    assert_eq!(n, 7 << shifts[0] | 3 << shifts[1] | 2 << shifts[2] | 5);
    assert!(page.contains(&format!(
        "Tile (7, 3, 2, 5) is `7 << {} | 3 << {} | 2 << {} | 5`.",
        shifts[0], shifts[1], shifts[2]
    )));
    assert_eq!(ww_tape::TileLayout::new(&[(10, 1); 20]).unwrap().bits(), 80);
    assert!(page.contains("Twenty axes of 10 values each take 80 bits"));
}

/// The block kinds table on the page against `BlockKind`.
#[test]
fn format_page_kinds_are_block_kinds() {
    let rows = table("../docs/format.md", "| Kind | Block |");
    let kinds = [
        (1, Some(BlockKind::Records), "records"),
        (2, None, "reserved"),
        (3, Some(BlockKind::Events), "events chunk"),
        (4, Some(BlockKind::Series), "series chunk"),
        (5, Some(BlockKind::Parity), "parity"),
        (6, Some(BlockKind::Summary), "summary"),
        (7, Some(BlockKind::Index), "index"),
        (8, Some(BlockKind::Close), "close"),
        (9, Some(BlockKind::Tail), "tail"),
        (10, Some(BlockKind::PieceHead), "piece head"),
        (11, Some(BlockKind::POSTINGS), "postings"),
        (12, Some(BlockKind::DICTIONARY), "dictionary"),
        (13, Some(BlockKind::AppendHead), "append head"),
        (14, Some(BlockKind::CloseSummary), "close summary"),
        (15, Some(BlockKind::CodedRecords), "coded records"),
        (16, Some(BlockKind::KeyedPuts), "keyed puts"),
        (17, Some(BlockKind::TileSummary), "tile summary"),
        (18, Some(BlockKind::Levels), "levels chunk"),
    ];
    assert_eq!(rows.len(), kinds.len());
    for (row, (n, kind, name)) in rows.iter().zip(kinds) {
        assert_eq!(row[0], n.to_string());
        assert!(row[1].starts_with(name), "kind {n} is {name}: {row:?}");
        match kind {
            Some(kind) => assert_eq!(BlockKind::from_u8(n), kind),
            None => assert_eq!(n, ww_tape::RESERVED_KIND),
        }
    }
    assert!(matches!(BlockKind::from_u8(11), BlockKind::Other(11)));
}

/// A cap's value as the page writes it: `64 MiB`, `64 MiB - 36`, `16 Mi`, `2^55`, `14562`.
fn amount(text: &str) -> u64 {
    let (text, minus) = match text.split_once(" - ") {
        Some((a, b)) => (a, b.parse::<u64>().unwrap()),
        None => (text, 0),
    };
    let value = if let Some((base, exp)) = text.split_once('^') {
        base.parse::<u64>().unwrap().pow(exp.parse().unwrap())
    } else {
        let (n, unit) = text.split_once(' ').unwrap_or((text, ""));
        let shift = match unit {
            "" => 0,
            "Ki" | "KiB" => 10,
            "Mi" | "MiB" => 20,
            "GiB" => 30,
            other => panic!("unit {other}"),
        };
        n.parse::<u64>().unwrap() << shift
    };
    value - minus
}

/// The caps of the format page's first table, in its order: name and value.
fn page_caps() -> Vec<(&'static str, u64)> {
    vec![
        ("MAX_BLOCK_LEN", ww_tape::MAX_BLOCK_LEN as u64),
        ("DECODED_BODY_MAX", ww_tape::body::DECODED_BODY_MAX as u64),
        ("LZ4_DECODED_MAX", ww_tape::lz4::LZ4_DECODED_MAX as u64),
        ("MAX_BLOCK_CLOCKS", ww_tape::MAX_BLOCK_CLOCKS as u64),
        ("MAX_RECORD_HEAD", ww_tape::MAX_RECORD_HEAD as u64),
        ("MAX_CLOCK_TABLE", ww_tape::MAX_CLOCK_TABLE as u64),
        ("MAX_COLUMNS", ww_tape::chunk::MAX_COLUMNS as u64),
        (
            "SEGMENT_SHIFT_MAX",
            ww_tape::chunk::SEGMENT_SHIFT_MAX.into(),
        ),
        ("MAX_SEGMENTS", ww_tape::chunk::MAX_SEGMENTS as u64),
        ("SERIES_ITEMS_MAX", ww_tape::chunk::SERIES_ITEMS_MAX.into()),
        ("FLAG_RUNS_MAX", ww_tape::flag_runs::FLAG_RUNS_MAX as u64),
        ("WIDTH_MAX", ww_tape::bitpack::WIDTH_MAX.into()),
        (
            "KERNEL_WIDTH_MAX",
            ww_tape::bitpack::KERNEL_WIDTH_MAX.into(),
        ),
        ("SLOPE_MAX", ww_tape::times::SLOPE_MAX as u64),
        ("ITEMS_MAX", ww_tape::times::ITEMS_MAX as u64),
        ("INDEX_LEN_MAX", ww_tape::index::INDEX_LEN_MAX as u64),
        (
            "CHECKPOINT_ENTRIES_MAX",
            ww_tape::index::CHECKPOINT_ENTRIES_MAX as u64,
        ),
        (
            "INDEX_PAGE_ENTRIES_MAX",
            ww_tape::index::INDEX_PAGE_ENTRIES_MAX.into(),
        ),
        (
            "STRETCH_SCALE_LEN_MAX",
            ww_tape::index::STRETCH_SCALE_LEN_MAX as u64,
        ),
        ("NODE_SHIFT_MAX", ww_tape::summary::NODE_SHIFT_MAX.into()),
        ("LEVEL_MAX", ww_tape::summary::LEVEL_MAX.into()),
        ("SCALE_LEN_MAX", ww_tape::series::SCALE_LEN_MAX as u64),
        ("FACTOR_MAX", ww_tape_summary::FACTOR_MAX),
        (
            "SeriesSummarySpec::BASE_SHIFT_MAX",
            ww_tape::summary::SeriesSummarySpec::BASE_SHIFT_MAX.into(),
        ),
        (
            "SERIES_CHANNELS_MAX",
            ww_tape::series::SERIES_CHANNELS_MAX.into(),
        ),
        (
            "GRID_FIXED_AXES_MAX",
            ww_tape::grid::GRID_FIXED_AXES_MAX as u64,
        ),
        ("AXIS_NAME_LEN_MAX", ww_tape::grid::AXIS_NAME_LEN_MAX as u64),
        ("GRID_LISTED_MAX", ww_tape::grid::GRID_LISTED_MAX.into()),
        ("GRID_TILE_CELLS_MAX", ww_tape::grid::GRID_TILE_CELLS_MAX),
        (
            "GRID_OVERVIEW_LEVELS_MAX",
            u64::from(ww_tape::grid::GRID_OVERVIEW_LEVELS_MAX),
        ),
        ("TILE_NUMBER_BITS", ww_tape::grid::TILE_NUMBER_BITS.into()),
        ("SIGNAL_WIDTH_MAX", ww_tape::levels::SIGNAL_WIDTH_MAX as u64),
        ("BANK_SIGNALS_MAX", ww_tape::levels::BANK_SIGNALS_MAX as u64),
        ("BANK_WIRES_MAX", ww_tape::levels::BANK_WIRES_MAX as u64),
        ("BANK_NAMES_MAX", ww_tape::bank::BANK_NAMES_MAX as u64),
        ("BANK_SCOPES_MAX", ww_tape::bank::BANK_SCOPES_MAX as u64),
        (
            "STRETCH_CHANGES_MAX",
            ww_tape::levels::STRETCH_CHANGES_MAX as u64,
        ),
        ("STRETCH_BITS_MAX", ww_tape::levels::STRETCH_BITS_MAX as u64),
        (
            "LEVELS_CHANGES_MAX",
            ww_tape::levels::LEVELS_CHANGES_MAX as u64,
        ),
        (
            "LEVELS_STRETCHES_MAX",
            ww_tape::levels::LEVELS_STRETCHES_MAX as u64,
        ),
        ("LEVELS_COST_MAX", ww_tape::levels::LEVELS_COST_MAX as u64),
        ("GAP_MAX_MAX", ww_tape::GAP_MAX_MAX.into()),
        ("GAP_PROBES_MAX", ww_tape::GAP_PROBES_MAX.into()),
        ("GAP_CHECKS_MAX", ww_tape::GAP_CHECKS_MAX.into()),
        ("STATE_KEY_LEN_MAX", ww_tape::STATE_KEY_LEN_MAX as u64),
        ("STATE_READ_MAX", ww_tape::reader::STATE_READ_MAX.get()),
        ("LAYOUT_READ_MAX", ww_tape::reader::LAYOUT_READ_MAX.get()),
        ("INDEX_STARTS_MAX", ww_tape::reader::INDEX_STARTS_MAX as u64),
        (
            "AROUND_CHECKS_MAX",
            ww_tape::reader::AROUND_CHECKS_MAX as u64,
        ),
    ]
}

/// The caps of walks and the writer, in the order of the format page's second table.
fn walk_caps() -> Vec<(&'static str, u64)> {
    vec![
        ("RESYNC_AHEAD_MAX", ww_tape::RESYNC_AHEAD_MAX as u64),
        ("RESYNC_SEQS_MAX", ww_tape::RESYNC_SEQS_MAX as u64),
        (
            "DEFERRED_BYTES_MAX",
            ww_tape::writer::DEFERRED_BYTES_MAX as u64,
        ),
        ("UNIT_CHUNKS_MAX", ww_tape::writer::UNIT_CHUNKS_MAX as u64),
        (
            "END_COPIES_RUN_MAX",
            ww_tape::writer::end_copies::END_COPIES_RUN_MAX.get(),
        ),
        (
            "FIRST_COPY_RUN_RESERVE",
            ww_tape::writer::FIRST_COPY_RUN_RESERVE as u64,
        ),
        ("RUN_BLOCKS_MAX", ww_tape::RUN_BLOCKS_MAX as u64),
        ("RELAY_GROUPS_MAX", ww_tape::RELAY_GROUPS_MAX as u64),
        ("RELAY_HELD_BYTES_MAX", ww_tape::RELAY_HELD_BYTES_MAX as u64),
        (
            "RELAY_RECORD_OVERHEAD",
            ww_tape::RELAY_RECORD_OVERHEAD as u64,
        ),
        ("VERIFY_LISTS_MAX", ww_tape::reader::VERIFY_LISTS_MAX as u64),
        (
            "VERIFY_STRETCHES_MAX",
            ww_tape::reader::VERIFY_STRETCHES_MAX as u64,
        ),
        ("TRACKS_PER_PIECE_MAX", ww_tape::TRACKS_PER_PIECE_MAX as u64),
        ("ENDED_RANGES_MAX", ww_tape::ENDED_RANGES_MAX as u64),
        ("HEAD_TRACKS_MAX", ww_tape::HEAD_TRACKS_MAX as u64),
        (
            "CLOSE_SUMMARY_MAX",
            ww_tape::piece::CLOSE_SUMMARY_MAX as u64,
        ),
        ("REMOVED_PIECES_MAX", ww_tape::REMOVED_PIECES_MAX as u64),
        ("REMOVED_HOLES_MAX", ww_tape::REMOVED_HOLES_MAX as u64),
        ("WALK_MISS_BASE_MAX", ww_tape::piece::WALK_MISS_BASE_MAX),
        (
            "WALK_MISS_PER_BYTE_MAX",
            ww_tape::piece::WALK_MISS_PER_BYTE_MAX,
        ),
        ("RESUME_LOOK_MAX", ww_tape::writer::RESUME_LOOK_MAX),
        (
            "RESUME_PROBES_MAX",
            ww_tape::writer::RESUME_PROBES_MAX as u64,
        ),
    ]
}

/// Each table of caps on the page holds every cap of its kind, in order, at the constant's value.
#[test]
fn format_page_caps_are_the_constants() {
    for (header, caps) in [
        ("| Cap | Value | Bounds |", page_caps()),
        ("| Walk or writer cap | Value | Bounds |", walk_caps()),
    ] {
        let rows = table("../docs/format.md", header);
        let names: Vec<&str> = rows.iter().map(|r| r[0].as_str()).collect();
        let expected: Vec<&str> = caps.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names, expected,
            "{header}: the page lists every cap, in order"
        );
        for (row, (name, value)) in rows.iter().zip(&caps) {
            assert_eq!(amount(&row[1]), *value, "{name} is {}", row[1]);
        }
    }
}

/// The crate docs' table of caps holds every cap of both tables of the page but those of `ww_tape_summary`, at the
/// constant's value.
#[test]
fn crate_docs_caps_are_the_constants() {
    let text = read("../ww_tape/src/lib.rs");
    let listed: std::collections::BTreeMap<String, u64> = text
        .lines()
        .filter_map(|l| l.strip_prefix("//! | ["))
        .map(|l| {
            let (name, rest) = l.split_once(']').unwrap();
            let value = rest.split('|').nth(1).unwrap().trim();
            (name.to_owned(), amount(value))
        })
        .collect();
    let expected: std::collections::BTreeMap<String, u64> = page_caps()
        .into_iter()
        .chain(walk_caps())
        .filter(|(n, _)| *n != "FACTOR_MAX")
        .map(|(n, v)| (n.to_owned(), v))
        .collect();
    assert_eq!(listed, expected);
}

/// The piece head and close rows on the page, read from a chain of two pieces: owner, track hash, records and the
/// row lengths at the page's offsets, the hash a fold of the track's records.
#[test]
fn format_page_piece_rows_read_a_chain() {
    use ww_tape::{ChainOptions, MemPieces, OwnerId, PieceChain, TrackHash};
    let head = layout("previous session tag");
    let head_rows = layout("track hash before");
    let close = layout("removed-piece row length");
    let close_rows = layout("track hash after");
    let tapes = MemPieces::new();
    let mut chain = PieceChain::create_on(
        tapes.clone(),
        OwnerId([7; 32]),
        0,
        &[],
        ChainOptions::default(),
    )
    .unwrap();
    let defs = crate::definitions::base_defs();
    for n in 0..3 {
        let block = crate::pieces::records(chain.writer().unwrap().next_id(), n);
        chain.write_block(defs, &block).unwrap();
    }
    chain.cut_now(defs).unwrap();
    let block = crate::pieces::records(chain.writer().unwrap().next_id(), 3);
    chain.write_block(defs, &block).unwrap();
    let done = chain.close().unwrap();
    let fold = |n: i64| (0..n).fold(TrackHash::START, |h, k| h.record(k, &[k as u8; 30]));

    let second = tapes.get(&done[1].tape).unwrap().unwrap().to_vec().unwrap();
    // the piece head is the first block, one row: the track of records with its hash after piece 0
    assert_eq!(offsets(&head, "track row length"), [144]);
    assert_eq!(offsets(&close, "track row length"), [34]);
    assert_eq!(u16::from_le_bytes([second[144], second[145]]), 96);
    let head_row = 32 + 120;
    let owner_at = offsets(&head_rows, "owner")[0];
    let hash_before = offsets(&head_rows, "track hash before")[0];
    assert_eq!(second[head_row + owner_at..][..32], [0; 32]);
    assert_eq!(second[head_row + hash_before..][..32], fold(3).0);
    // its flags: none for a chain written whole
    assert_eq!(offsets(&head_rows, "flags"), [12]);
    assert_eq!(second[head_row + 12..][..4], [0; 4]);

    let close_at = (done[1].piece.len as usize) - ww_tape::TAIL_LEN;
    let tail = ww_tape::Tail::read(&second[close_at..]).unwrap();
    let f = &second[tail.close_offset as usize..];
    assert_eq!(u16::from_le_bytes([f[34], f[35]]), 136);
    let close_row = 192;
    let records = offsets(&close_rows, "records")[0];
    let hash_after = offsets(&close_rows, "track hash after")[0];
    assert_eq!(
        u64::from_le_bytes(f[close_row + records..][..8].try_into().unwrap()),
        1
    );
    assert_eq!(f[close_row + hash_after..][..32], fold(4).0);
    assert_eq!(done[1].piece.tracks[0].hash, fold(4));
    // a piece written whole: no row flag
    let flags = offsets(&close_rows, "flags")[0];
    assert_eq!(f[close_row + flags..][..4], [0; 4]);
}

/// The integrity reservations on the page against their constants: written as full integrity, refused otherwise.
#[test]
fn format_page_integrity_fields_are_the_constants() {
    assert_eq!(ww_tape::FLAG_REPEAT, 1 << 1);
    assert_eq!(ww_tape::FLAG_PAYLOAD_UNCHECKED, 1 << 3);
    let flags = table("../docs/format.md", "| Bit | Flag | Marks |");
    for (bit, name) in [("1", "FLAG_REPEAT"), ("3", "FLAG_PAYLOAD_UNCHECKED")] {
        let r = flags.iter().find(|r| r[0] == bit).unwrap();
        assert_eq!(r[1], name);
        assert!(
            r[2].starts_with("no flag: part of the block contract"),
            "{r:?}"
        );
    }
    assert_eq!(ww_tape::index::ENTRY_UNHASHED, 1 << 2);
    let entry_flags = table("../docs/format.md", "| Entry bit | Marks |");
    assert_eq!(entry_flags[2], ["2", "unhashed: no unit hash"]);
    use ww_tape::Integrity;
    let levels = [
        (Integrity::Full, 0, "Full"),
        (Integrity::CrcOnly, 1, "CrcOnly"),
        (Integrity::None, 2, "None"),
    ];
    for (level, byte, name) in levels {
        assert_eq!(level as u8, byte);
        assert_eq!(u8::from(level), byte);
        assert_eq!(Integrity::try_from(byte), Ok(level));
        assert_eq!(format!("{level:?}"), name);
    }
    let head = layout("integrity");
    let integrity = row(&head, "146", "u8", "integrity");
    assert!(
        integrity
            .meaning
            .contains("Integrity`: 0 Full, 1 CrcOnly, 2 None;"),
        "{}",
        integrity.meaning
    );
}

/// The rows of the index block, its entries and their flags that the chain test below reads.
#[test]
fn format_page_index_rows_are_the_entries() {
    let entry_flags = table("../docs/format.md", "| Entry bit | Marks |");
    let marks: Vec<&str> = entry_flags.iter().map(|r| r[1].as_str()).collect();
    assert!(marks[0].starts_with("repeat"), "{marks:?}");
    assert!(marks[1].starts_with("range"), "{marks:?}");
    assert_eq!(
        marks[3],
        "relation break (events chunk) or grid start (series chunk of level 0)"
    );
    assert!(marks[4].starts_with("tile"), "{marks:?}");
    let entries = layout("unit hash");
    for (offset, size, name, meaning) in [
        (
            "72",
            "u64",
            "smallest value",
            "of the track's range relation in an events chunk (flag bit 1), else 0",
        ),
        ("80", "u64", "largest value", "of that relation, else 0"),
        (
            "72",
            "u128",
            "tile number",
            "a grid chunk's or a tile summary's (flag bit 4), in place of the range, else 0",
        ),
        ("88", "[32]", "unit hash", "a chunk's, else 0"),
    ] {
        assert_eq!(row(&entries, offset, size, name).meaning, meaning);
    }
    let index = layout("entries offset");
    assert_eq!(
        row(&index, "32", "u32", "entries offset").meaning,
        "from the block start"
    );
    assert_eq!(
        row(&index, "58", "u16", "entry length").meaning,
        format!("{} or more", ww_tape::index::ENTRY_LEN)
    );
    for (offset, field, len) in [
        ("64", "directory offset", ww_tape::index::DIR_AT),
        ("66", "list length", ww_tape::index::LIST_LEN),
        ("68", "page row length", ww_tape::index::PAGE_LEN),
        ("70", "stretch row length", ww_tape::index::STRETCH_LEN),
    ] {
        assert!(
            row(&index, offset, "u16", field)
                .meaning
                .ends_with(&format!("{len} or more")),
            "{field}"
        );
    }
    row(&layout("integrity"), "146", "u8", "integrity");
}

/// The index entry's range pair, flag bit 1 and unit hash, the head and close rows' owner and the piece head's
/// integrity byte on the page, read from a chain of two pieces of a track with a range relation and an owner.
#[test]
fn format_page_relations_and_owner_read_a_chain() {
    use ww_tape::{ChainOptions, Describe, MemPieces, OwnerId, PieceChain, TrackDef};
    let owner = [9u8; 32];
    let Describe::Track(t) = crate::relations::decoded() else {
        unreachable!("decoded() gives a track")
    };
    let def = Describe::Track(TrackDef { owner, ..t });
    let defs =
        crate::definitions::held(&[crate::definitions::clock(crate::definitions::CLOCK), def]);
    let tapes = MemPieces::new();
    let mut chain = PieceChain::create_on(
        tapes.clone(),
        OwnerId([7; 32]),
        0,
        &[],
        ChainOptions::default(),
    )
    .unwrap();
    let chunks: [(u64, Vec<u64>); 2] = [(0, vec![100, 100, 101]), (3, vec![105, 107])];
    for (i, (first, sources)) in chunks.iter().enumerate() {
        if i == 1 {
            chain.cut_now(&defs).unwrap();
        }
        let (head, cols) =
            crate::relations::relation_chunk(*first, sources, &vec![1; sources.len()]);
        let cols: Vec<_> = cols.iter().map(|(s, b)| (*s, b.as_slice())).collect();
        chain.write_chunk(&defs, &head, &cols).unwrap();
    }
    let done = chain.close().unwrap();
    assert_eq!(done.len(), 2);
    let second = tapes.get(&done[1].tape).unwrap().unwrap().to_vec().unwrap();
    // byte 146 of the piece head, the first block: Full; 3 there, its CRC made good, is no level, which is refused
    assert_eq!(second[146], 0);
    let mut unknown = second.clone();
    unknown[146] = 3;
    let head_len = ww_tape::block_len(&unknown).unwrap();
    let crc = crc::Crc::<u32>::new(&crc::CRC_32_ISCSI).checksum(&unknown[..head_len - 4]);
    unknown[head_len - 4..head_len].copy_from_slice(&crc.to_le_bytes());
    let refused = ww_tape::TapeReader::open(&unknown[..]).unwrap();
    assert_eq!(
        refused.head(0).unwrap().error,
        Some(ww_tape::index::IndexError::UnknownIntegrity { level: 3 })
    );
    // the head row carries the track over with its owner (head rows from 152)
    let head_row = 32 + 120;
    assert_eq!(second[head_row + 32..][..32], owner);
    // the close row names the owner (rows from 176, owner at 56)
    let close_at = (done[1].piece.len as usize) - ww_tape::TAIL_LEN;
    let tail = ww_tape::Tail::read(&second[close_at..]).unwrap();
    let f = &second[tail.close_offset as usize..];
    assert_eq!(f[192 + 56..][..32], owner);
    // the final index: the chunk's entry at the page's offsets
    let r = ww_tape::TapeReader::open(&second[..]).unwrap();
    let entry = r
        .entries(0)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == ww_tape::BlockKind::Events)
        .unwrap();
    assert_eq!(entry.range, Some((105, 107)));
    let final_at = r.pieces()[0].close.as_ref().unwrap().0.final_index.unwrap() as usize;
    let ix = &second[final_at..];
    let entries_at = u32::from_le_bytes(ix[32..36].try_into().unwrap()) as usize;
    let entry_len = usize::from(u16::from_le_bytes([ix[58], ix[59]]));
    assert_eq!(entry_len, ww_tape::index::ENTRY_LEN);
    let n = u32::from_le_bytes(ix[12..16].try_into().unwrap()) as usize;
    let e = (0..n)
        .map(|i| &ix[entries_at + i * entry_len..][..entry_len])
        .find(|e| u64::from_le_bytes(e[0..8].try_into().unwrap()) == entry.offset)
        .unwrap();
    assert_eq!(e[15] & 2, 2, "flag bit 1: the entry carries a range");
    assert_eq!(u64::from_le_bytes(e[72..80].try_into().unwrap()), 105);
    assert_eq!(u64::from_le_bytes(e[80..88].try_into().unwrap()), 107);
    assert_eq!(e[88..120], entry.unit.0);
    assert_ne!(entry.unit, ww_tape::UnitHash::NONE);
}
