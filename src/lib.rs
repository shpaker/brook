//! Local download engine. All commands are serialized by the profile owner.
mod chunks;
mod db;
mod download;
mod files;
mod http;
mod manager;
pub mod media;
pub mod media_tools;
pub mod podcast;
mod transfer;

pub use download::{
    Download,
    Status,
};
pub use http::{
    parse_url,
    public_address,
};
pub use manager::{
    Command,
    DownloadManager,
    DownloadOutcome,
    Downloads,
    Snapshot,
};
pub use uuid::Uuid;
