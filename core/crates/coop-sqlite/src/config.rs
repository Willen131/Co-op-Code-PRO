//! @layer L1
//! @purpose Shared writer, reader and maintenance limits
//! @invariants Passive checkpoints supplement the writer's automatic checkpoint
//! @public-surface SqlitePragmas

pub struct SqlitePragmas;

impl SqlitePragmas {
    pub const BUSY_TIMEOUT_MS: u32 = 5000;
    pub const JOURNAL_SIZE_LIMIT_BYTES: u64 = 128 * 1024 * 1024;
    pub const READ_POOL_SIZE: usize = 4;
    pub const WAL_PASSIVE_CHECKPOINT_FRAMES: u32 = 1000;
    pub const WAL_IDLE_CHECKPOINT_MS: u64 = 250;
    pub const WAL_IDLE_CHECKPOINT_BACKOFF_MS: [u64; 5] = [250, 500, 1_000, 2_000, 5_000];
    pub const WAL_AUTOCHECKPOINT_FRAMES: u32 = 10_000;
    pub const INCREMENTAL_VACUUM_MAX_PAGES: u32 = 1024;
    pub const CACHE_SIZE_KIB: i64 = -16_384;
    pub const MMAP_SIZE_BYTES: i64 = 16 * 1024 * 1024;
}
