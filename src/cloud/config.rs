pub const FIREBASE_API_KEY: &str = match option_env!("VENTUS_FIREBASE_API_KEY") {
    Some(v) => v,
    None => "",
};

pub const FIREBASE_PROJECT_ID: &str = match option_env!("VENTUS_FIREBASE_PROJECT_ID") {
    Some(v) => v,
    None => "",
};

pub const FIREBASE_AUTH_DOMAIN: &str = match option_env!("VENTUS_FIREBASE_AUTH_DOMAIN") {
    Some(v) => v,
    None => "",
};

pub const FIREBASE_APP_ID: &str = match option_env!("VENTUS_FIREBASE_APP_ID") {
    Some(v) => v,
    None => "",
};

pub const CLOUDINARY_CLOUD_NAME: &str = match option_env!("VENTUS_CLOUDINARY_CLOUD_NAME") {
    Some(v) => v,
    None => "",
};

pub const CLOUDINARY_UPLOAD_PRESET: &str = match option_env!("VENTUS_CLOUDINARY_UPLOAD_PRESET") {
    Some(v) => v,
    None => "",
};

/// `VENTUS_TEST_AUTH` and `VENTUS_TEST_DATABASE` point debug builds at a stand-in for the account
/// service and the database, such as the local Firebase emulators.
fn service(_test: &str, address: &str) -> String {
    #[cfg(debug_assertions)]
    if let Ok(stand_in) = std::env::var(_test) {
        let host = address.trim_start_matches("https://");
        return match _test {
            "VENTUS_TEST_AUTH" => format!("{stand_in}/{host}"),
            _ => stand_in,
        };
    }
    address.to_string()
}

pub fn accounts() -> String {
    service("VENTUS_TEST_AUTH", "https://identitytoolkit.googleapis.com")
}

pub fn tokens() -> String {
    service("VENTUS_TEST_AUTH", "https://securetoken.googleapis.com")
}

pub fn database() -> String {
    service("VENTUS_TEST_DATABASE", "https://firestore.googleapis.com")
}

pub fn is_configured() -> bool {
    !FIREBASE_API_KEY.is_empty() && !FIREBASE_PROJECT_ID.is_empty()
}

pub fn cloudinary_configured() -> bool {
    !CLOUDINARY_CLOUD_NAME.is_empty() && !CLOUDINARY_UPLOAD_PRESET.is_empty()
}
