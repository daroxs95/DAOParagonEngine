//! Borrow the installed Options artwork for the title's multiplayer screen.
//! Only the three visual symbols and their dependencies cross movie boundaries.

use crate::inline_imports::{inline_imported_assets, max_character_id};
use crate::patch::{self, Op, Value, do_op, join, push};
use ruffle_core::swf::{self, ExportedAsset, SwfStr, Tag};

const LIBRARY: &str = "paragon-lobby-skin.swf";
const SYMBOLS: [&str; 3] = ["ParagonPanel", "ParagonTab", "ParagonSubhead"];

fn asset(id: u16, name: &'static str) -> ExportedAsset<'static> {
    ExportedAsset {
        id,
        name: SwfStr::from_utf8_str(name),
    }
}

fn encode(movie: &swf::Swf<'_>) -> Option<Vec<u8>> {
    let mut header = movie.header.swf_header().clone();
    header.compression = swf::Compression::None;
    let mut out = Vec::new();
    swf::write_swf(&header, &movie.tags, &mut out).ok()?;
    Some(out)
}

fn library(options: &[u8]) -> Option<Vec<u8>> {
    // Both the nine-slice frame and the heading strip are unnamed. Locate them by
    // layout on the PC Game tab, not by character IDs that can change with mods.
    let game = patch::frame_placements(options, "Game");
    let at = |x, y| game.iter().find(|p| p.x == x && p.y == y).map(|p| p.character);
    let panel = at(27, 89)?;
    let heading = at(524, 131)?;
    let tab = patch::exported_character(options, "OptionTab")?;
    let buf = swf::decompress_swf(options).ok()?;
    let mut movie = swf::parse_swf(&buf).ok()?;
    if !movie
        .tags
        .iter()
        .any(|t| matches!(t, Tag::DefineScalingGrid { id, .. } if *id == panel))
    {
        return None;
    }

    // The title already owns an identically sized ButtonText with the localized
    // shared font. Reuse it for both tab states instead of importing another font.
    let exports = vec![
        asset(panel, SYMBOLS[0]),
        asset(tab, SYMBOLS[1]),
        asset(heading, SYMBOLS[2]),
        asset(patch::exported_character(options, "OptionTab_Text")?, "ButtonText"),
        asset(patch::exported_character(options, "OptionTab_Text_hi")?, "ButtonText"),
    ];
    movie.tags.retain_mut(|tag| match tag {
        Tag::DefineSprite(sprite) => {
            let strip = sprite.id == heading;
            sprite.tags.retain_mut(|child| match child {
                Tag::PlaceObject(p) => {
                    p.clip_actions = None;
                    // The heading's second child is the original Options category label.
                    !strip || p.depth == 1
                }
                Tag::ShowFrame | Tag::RemoveObject(_) => true,
                Tag::DoAction(data) => *data == [0x07, 0x00], // stop() on rollover frames
                _ => false,
            });
            true
        }
        Tag::DefineBitsLossless(_)
        | Tag::DefineBitsJpeg2 { .. }
        | Tag::DefineShape(_)
        | Tag::DefineScalingGrid { .. } => true,
        _ => false,
    });
    movie.tags.push(Tag::ExportAssets(exports));
    movie.tags.push(Tag::ShowFrame);
    encode(&movie)
}

/// Return an enhanced title SWF, or leave the caller's original intact if a
/// replacement UI does not supply the expected symbols.
pub fn apply(title: &[u8], options: &[u8]) -> Option<Vec<u8>> {
    patch::exported_character(title, "ButtonText")?;
    let lib = library(options)?;
    let buf = swf::decompress_swf(title).ok()?;
    let mut movie = swf::parse_swf(&buf).ok()?;
    let first = movie.tags.iter().position(|t| matches!(t, Tag::ShowFrame))?;
    let max = max_character_id(&movie.tags);
    max.checked_add(64)?; // leave space for the frame, both tab states and their bitmaps
    let imports = SYMBOLS
        .iter()
        .enumerate()
        .map(|(i, name)| asset(max + 1 + i as u16, name))
        .collect();
    movie.tags.insert(
        first,
        Tag::ImportAssets {
            url: SwfStr::from_utf8_str(LIBRARY),
            imports,
        },
    );
    let result = inline_imported_assets(&encode(&movie)?, &mut |url| (url == LIBRARY).then(|| lib.clone()));
    for (i, name) in SYMBOLS.iter().enumerate() {
        if patch::exported_character(&result, name)? != max + 1 + i as u16 {
            return None;
        }
    }
    // Use the ordinary title button callbacks, with no tab-group or options actions.
    patch::append_do_action(
        &result,
        &join(&[
            push(&[Value::text("SharedLibrary.PushButton")]),
            do_op(Op::GetVariable),
            push(&[Value::text(SYMBOLS[1]), Value::Integer(2), Value::text("Object")]),
            do_op(Op::GetVariable),
            push(&[Value::text("registerClass")]),
            do_op(Op::CallMethod),
            do_op(Op::Pop),
        ]),
    )
}
