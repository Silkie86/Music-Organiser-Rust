//! Bitwig Studio's files: `.bwproject`, and `.bwpreset`, `.bwclip` and `.bwcurve`, which are laid out the same.

pub mod arrangement;
pub mod automation;
pub mod curve;
pub mod encode;
pub mod format;
pub mod reader;

pub use encode::{Copier, clone_object, encode};
pub use format::{Blob, Document, Field, FileBytes, NotBitwig, ObjId, Object, Slot, Text, Value, decode, is_bitwig};
pub use reader::{
    BlobLimits, DAW, EXTENSIONS, OnTrack, Project, TrackNames, VERSION, ZIP_DAMAGED, category_kind, collected_names,
    copied_from, device_kind, each_blob, each_blob_within, extract_midi, extract_presets, read, read_from,
    read_project, saved_kind, track_names,
};
