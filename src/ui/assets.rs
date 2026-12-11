static LOGO_64_DATA_URL: &str = include_str!(concat!(env!("OUT_DIR"), "/logo_64_data_url.txt"));
static LOGO_TEXT_WHITE_DATA_URL: &str =
    include_str!(concat!(env!("OUT_DIR"), "/logo_text_white_data_url.txt"));
static LOGO_TEXT_BLACK_DATA_URL: &str =
    include_str!(concat!(env!("OUT_DIR"), "/logo_text_black_data_url.txt"));
static GOOGLE_SANS_DATA_URL: &str =
    include_str!(concat!(env!("OUT_DIR"), "/google_sans_data_url.txt"));
static WINDOW_ICON_32_RGBA: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/window_icon_32.rgba"));

pub fn google_sans_font_data_url() -> &'static str {
    GOOGLE_SANS_DATA_URL
}

pub fn logo_data_url() -> &'static str {
    LOGO_64_DATA_URL
}

pub fn logo_text_white_data_url() -> &'static str {
    LOGO_TEXT_WHITE_DATA_URL
}

pub fn logo_text_black_data_url() -> &'static str {
    LOGO_TEXT_BLACK_DATA_URL
}

pub fn window_icon_32_rgba() -> &'static [u8] {
    WINDOW_ICON_32_RGBA
}
