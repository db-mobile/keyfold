//! The type registry (CONCEPT section 10.1): the exact `TYPE` string of a
//! key picks its viewer. Both server ecosystems' module types are entries
//! of one table; a type that is not in it gets the raw viewer.

/// How a value is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Viewer {
    String,
    Hash,
    Set,
    Zset,
    List,
    Stream,
    /// A JSON document, read as formatted text.
    Json,
    /// Name and value rows from the type's info command.
    Facts,
    /// Samples of a time series, newest first.
    Series,
    /// `DUMP` size and a peek.
    Raw,
}

impl Viewer {
    pub fn name(self) -> &'static str {
        match self {
            Viewer::String => "string",
            Viewer::Hash => "hash",
            Viewer::Set => "set",
            Viewer::Zset => "zset",
            Viewer::List => "list",
            Viewer::Stream => "stream",
            Viewer::Json => "json",
            Viewer::Facts => "facts",
            Viewer::Series => "series",
            Viewer::Raw => "raw",
        }
    }
}

/// The command that describes a key of a module type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Info {
    Bloom,
    Cuckoo,
    TopK,
    CountMin,
    TDigest,
    VectorSet,
    TimeSeries,
}

/// One row of the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeEntry {
    pub key_type: &'static str,
    pub viewer: Viewer,
    pub info: Option<Info>,
    /// What the type is called on screen.
    pub label: &'static str,
}

const fn entry(key_type: &'static str, viewer: Viewer, info: Option<Info>, label: &'static str) -> TypeEntry {
    TypeEntry {
        key_type,
        viewer,
        info,
        label,
    }
}

/// Every type with a viewer. `ReJSON-RL` is the JSON type of Redis and of
/// Valkey's JSON module; `MBbloom--` is the Bloom filter of Redis and
/// `bloomfltr` the one of Valkey's Bloom module.
pub const TYPES: &[TypeEntry] = &[
    entry("string", Viewer::String, None, "string"),
    entry("hash", Viewer::Hash, None, "hash"),
    entry("set", Viewer::Set, None, "set"),
    entry("zset", Viewer::Zset, None, "sorted set"),
    entry("list", Viewer::List, None, "list"),
    entry("stream", Viewer::Stream, None, "stream"),
    entry("ReJSON-RL", Viewer::Json, None, "JSON"),
    entry("MBbloom--", Viewer::Facts, Some(Info::Bloom), "Bloom filter"),
    entry("bloomfltr", Viewer::Facts, Some(Info::Bloom), "Bloom filter"),
    entry("MBbloomCF", Viewer::Facts, Some(Info::Cuckoo), "cuckoo filter"),
    entry("TopK-TYPE", Viewer::Facts, Some(Info::TopK), "top-k"),
    entry("CMSk-TYPE", Viewer::Facts, Some(Info::CountMin), "count-min sketch"),
    entry("TDIS-TYPE", Viewer::Facts, Some(Info::TDigest), "t-digest"),
    entry("vectorset", Viewer::Facts, Some(Info::VectorSet), "vector set"),
    entry("TSDB-TYPE", Viewer::Series, Some(Info::TimeSeries), "time series"),
];

/// The registry row of a `TYPE` string.
pub fn lookup(key_type: &str) -> Option<&'static TypeEntry> {
    TYPES.iter().find(|t| t.key_type == key_type)
}

/// The viewer of a `TYPE` string; raw for a type without one.
pub fn viewer_for(key_type: &str) -> Viewer {
    lookup(key_type).map_or(Viewer::Raw, |t| t.viewer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_type_gets_the_raw_viewer() {
        assert_eq!(viewer_for("someday-TYPE"), Viewer::Raw);
        assert_eq!(viewer_for("none"), Viewer::Raw);
        assert_eq!(viewer_for("json"), Viewer::Raw);
    }

    #[test]
    fn both_ecosystems_share_viewers() {
        assert_eq!(viewer_for("ReJSON-RL"), Viewer::Json);
        assert_eq!(viewer_for("MBbloom--"), Viewer::Facts);
        assert_eq!(viewer_for("bloomfltr"), Viewer::Facts);
        assert_eq!(lookup("MBbloom--").unwrap().info, lookup("bloomfltr").unwrap().info);
        assert_eq!(viewer_for("TSDB-TYPE"), Viewer::Series);
    }

    #[test]
    fn the_table_is_consistent() {
        for (i, t) in TYPES.iter().enumerate() {
            assert!(
                TYPES[..i].iter().all(|o| o.key_type != t.key_type),
                "{} is listed twice",
                t.key_type
            );
            let needs_info = matches!(t.viewer, Viewer::Facts | Viewer::Series);
            assert_eq!(t.info.is_some(), needs_info, "{}", t.key_type);
        }
    }
}
