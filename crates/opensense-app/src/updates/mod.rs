//! Updates from GitHub Releases: finding and verifying them (`github`), Windows' HTTP client (`http`), and applying
//! them to an installed or portable copy (`installer`, `portable`).

pub mod github;
pub mod http;
pub mod installer;
pub mod portable;
