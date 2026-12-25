//! Colours shared by the canvas, the minimap and the SVG export.
use crate::design::{tone, Tone};
use iced::color;

pub const CANVAS: Tone = tone(color!(0x11151d), color!(0xeef1f6));
pub const DOTS: Tone = tone(color!(0x2b3341), color!(0xd0d8e3));
pub const SHADOW: Tone = tone(color!(0x090d14), color!(0xd5dce6));
pub const CARD: Tone = tone(color!(0x1b212c), color!(0xffffff));
pub const CARD_DIM: Tone = tone(color!(0x161b24), color!(0xf5f7fa));
pub const CARD_EDGE: Tone = tone(color!(0x414e62), color!(0xa9b5c6));
pub const RULE: Tone = tone(color!(0x354254), color!(0xc6cfdb));
pub const LINKED: Tone = tone(color!(0x498f90), color!(0x4fa394));
pub const LINK: Tone = tone(color!(0x739ac5), color!(0x5b83b0));
pub const LINK_DIM: Tone = tone(color!(0x384454), color!(0xc3ccd8));
pub const TITLE: Tone = tone(color!(0xedf4ff), color!(0x1a2230));
pub const NAME: Tone = tone(color!(0xdbe4f3), color!(0x2b3648));
pub const KIND: Tone = tone(color!(0x9baec8), color!(0x566378));
pub const GLYPH: Tone = tone(color!(0x78b8ff), color!(0x1c5cb0));
pub const MAP: Tone = tone(color!(0x0b0f16), color!(0xffffff));
pub const BLOCK: Tone = tone(color!(0x5b6b84), color!(0x9aa8bb));
