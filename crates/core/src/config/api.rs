//! Settings for the application's OpenAPI document.

use super::Section;

/// The information clients see in the API reference.
///
/// Read the settings with `laravel::config().api`. The title and server URL fall back to
/// the application's name and URL, so most applications only need to set `API_VERSION`.
#[derive(Clone, Debug, Section)]
pub struct Api {
    /// The title of the API reference.
    #[env("API_TITLE")]
    pub title: Option<String>,
    /// The version of the API, independent of the OpenAPI specification version.
    #[env("API_VERSION", default = "1.0.0")]
    pub version: String,
    /// The base URL for API requests, without the prefix already on the routes.
    #[env("API_SERVER")]
    pub server: Option<String>,
}
