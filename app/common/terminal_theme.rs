//! Map OX Arcade colors onto the terminal's default colors and ANSI palette.

use ox_host_web::terminal_protocol::ClientTheme;

fn rgb(color: u32) -> [u8; 3] {
    let [_, red, green, blue] = color.to_be_bytes();
    [red, green, blue]
}

pub(crate) fn terminal_theme(
    [
        foreground,
        background,
        accent,
        error,
        success,
        warning,
        muted,
    ]: [u32; 7],
    light: bool,
) -> ClientTheme {
    let (blue, magenta, cyan) = if light {
        (0x234bbb, 0x81278c, 0x006364)
    } else {
        (0x89a9fa, 0xd6a6ec, 0x87d8df)
    };
    ClientTheme {
        foreground: rgb(foreground),
        background: rgb(background),
        cursor: rgb(accent),
        ansi: [
            0x17171c, error, success, warning, blue, magenta, cyan, 0xe2e2ee, muted, error,
            success, warning, blue, magenta, cyan, 0xfcfcff,
        ]
        .map(rgb),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_colors_follow_the_theme_and_xterm_color_indices() {
        let theme = terminal_theme(
            [
                0xf0eff8, 0x12131f, 0xa6b9ff, 0xe17b82, 0x92d9bc, 0xf3bc80, 0xb4b7ce,
            ],
            false,
        );
        let palette = theme.palette();
        assert_eq!(theme.foreground, [240, 239, 248]);
        assert_eq!(theme.background, [18, 19, 31]);
        assert_eq!(palette[1], [225, 123, 130]);
        assert_eq!(palette[16], [0, 0, 0]);
        assert_eq!(palette[21], [0, 0, 255]);
        assert_eq!(palette[46], [0, 255, 0]);
        assert_eq!(palette[196], [255, 0, 0]);
        assert_eq!(palette[231], [255, 255, 255]);
        assert_eq!(palette[232], [8; 3]);
        assert_eq!(palette[255], [238; 3]);
    }
}
