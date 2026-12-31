//! Seven-pixel icons shared by Desktop and Mobile.
use crate::runtime::{Route, Runtime};

/// Paired closing quotation marks with stepped tails.
pub const QUOTE_PIXELS: [u8; 7] = [
    0b0000000, 0b1110111, 0b1110111, 0b1110111, 0b0110011, 0b1100110, 0b0000000,
];

pub const SIDE_CHAT_PIXELS: [u8; 7] = [
    0b0111110, 0b1000001, 0b1011101, 0b1000001, 0b0111110, 0b0110000, 0b0100000,
];

pub fn cartridge_for_route(route: &Route) -> Cartridge {
    Cartridge::for_source(route.runtime, route.is_api())
}

#[derive(Clone, Copy)]
pub enum Cartridge {
    Codex,
    Claude,
    Antigravity,
    Api,
    Worker,
}
impl Cartridge {
    /// Saved rows may have lost their model alias but still know the source and billing.
    pub fn for_source(runtime: Runtime, api: bool) -> Self {
        if api {
            return Self::Api;
        }
        match runtime {
            Runtime::Codex => Self::Codex,
            Runtime::Claude => Self::Claude,
            Runtime::Antigravity => Self::Antigravity,
            Runtime::OpenCode | Runtime::Oxa => Self::Api,
        }
    }

    /// A seven-by-seven bitmap, with each row encoded most-significant pixel first.
    pub fn pixels(self) -> [u8; 7] {
        match self {
            Self::Codex => [
                0b0100010, 0b0010100, 0b0111110, 0b1101011, 0b1111111, 0b0101010, 0b1000001,
            ],
            Self::Claude => [
                0b0001000, 0b0101010, 0b0011100, 0b1111111, 0b0011100, 0b0101010, 0b0001000,
            ],
            Self::Antigravity => [
                0b0000110, 0b0011001, 0b0100010, 0b1010101, 0b0100010, 0b1001100, 0b0110000,
            ],
            Self::Api => [
                0b0001000, 0b0011100, 0b0110110, 0b1100011, 0b0110110, 0b0011100, 0b0001000,
            ],
            Self::Worker => [
                0b0001000, 0b0011100, 0b1111111, 0b1010101, 0b1111111, 0b0010100, 0b0100010,
            ],
        }
    }
}

/// Two hollow terminals joined by a stepped signal trace.
pub const RELAY_PIXELS: [u8; 7] = [
    0b1110000, 0b1011100, 0b1110100, 0b0011100, 0b0010111, 0b0011101, 0b0000111,
];
