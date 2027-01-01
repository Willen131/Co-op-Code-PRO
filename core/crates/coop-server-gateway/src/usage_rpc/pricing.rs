//! Shared USD rates for history buckets and projected turns.
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

pub(super) const CACHE: &str = "userdata/usage-model-rates.json";
pub(super) const LIMIT: u64 = 24 * 1024 * 1024;

fn read_json(path: &Path) -> Value {
    let mut data = Vec::new();
    if let Ok(file) = fs::File::open(path)
        && file.take(LIMIT + 1).read_to_end(&mut data).is_ok()
        && data.len() <= LIMIT as usize
        && let Ok(value) =
            serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data))
    {
        return value;
    }
    Value::Null
}

pub(super) fn cache(home: &Path) -> Value {
    read_json(&home.join(CACHE))
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Rates {
    input: f64,
    read: f64,
    write: f64,
    output: f64,
}

impl Rates {
    fn parse(value: &Value, keys: [&str; 4], scale: f64) -> Option<Self> {
        let [input, read, write, output] = keys;
        let rate = |key: &str| {
            value[key]
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.)
                .map(|n| n / scale)
        };
        let input = rate(input)?;
        let optional = |key| {
            if value.get(key).is_none() {
                Some(input)
            } else {
                rate(key)
            }
        };
        Some(Self {
            input,
            read: optional(read)?,
            write: optional(write)?,
            output: rate(output)?,
        })
    }

    pub(super) fn catalog(value: &Value) -> Option<Self> {
        Self::parse(
            value,
            [
                "input_cost_per_token",
                "cache_read_input_token_cost",
                "cache_creation_input_token_cost",
                "output_cost_per_token",
            ],
            1.,
        )
    }

    pub(super) fn configured(value: &Value) -> Option<Self> {
        Self::parse(
            value,
            [
                "inputCostPerMillionTokens",
                "cacheReadCostPerMillionTokens",
                "cacheWriteCostPerMillionTokens",
                "outputCostPerMillionTokens",
            ],
            1_000_000.,
        )
    }

    // Input here excludes both cache reads and writes. Reasoning is already in output.
    pub(crate) fn costs(self, input: u64, cached: u64, created: u64, output: u64) -> [f64; 5] {
        [
            self.input * input as f64,
            self.read * cached as f64,
            self.write * created as f64,
            self.output * output as f64,
            (self.input - self.read) * cached as f64,
        ]
    }
}

type Catalog = HashMap<String, Rates>;
type Stamp = Option<(SystemTime, u64)>;

struct Snapshot {
    home: PathBuf,
    stamps: [Stamp; 2],
    rates: Arc<Catalog>,
}

// A server normally has one home. Retain only the numeric rates, never the settings document.
pub(crate) fn for_database(db: &rusqlite::Connection) -> Arc<Catalog> {
    static LAST: Mutex<Option<Snapshot>> = Mutex::new(None);
    let Some(parent) = db.path().map(Path::new).and_then(Path::parent) else {
        return Arc::default();
    };
    let home = if parent.ends_with("userdata") {
        parent.parent().unwrap_or(parent)
    } else {
        parent
    };
    let settings = home.join("userdata/settings.json");
    let stamps = [home.join(CACHE), settings.clone()].map(|path| {
        let meta = fs::metadata(path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    });
    let mut last = LAST.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(snapshot) = last.as_ref()
        && snapshot.home == home
        && snapshot.stamps == stamps
    {
        return snapshot.rates.clone();
    }

    let mut rates = Catalog::new();
    for (source, parse) in [
        (
            &cache(home)["document"],
            Rates::catalog as fn(&Value) -> Option<Rates>,
        ),
        (
            &read_json(&settings)["usagePriceOverrides"],
            Rates::configured,
        ),
    ] {
        if let Some(entries) = source.as_object() {
            rates.extend(
                entries
                    .iter()
                    .filter_map(|(model, value)| Some((model.clone(), parse(value)?))),
            );
        }
    }
    let rates = Arc::new(rates);
    *last = Some(Snapshot {
        home: home.to_owned(),
        stamps,
        rates: rates.clone(),
    });
    rates
}
