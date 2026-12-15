//! KMA instrumentation: counters, bounded event log and log formatting.

use alloc::collections::VecDeque;
use alloc::string::String;
use core::fmt;

use super::quotas::KmaQuotaError;

/// Default capacity of the in-memory KMA event ring.
pub const KMA_EVENT_LOG_CAPACITY: usize = 64;

/// Cumulative loader and lifecycle counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KmaStats {
    /// Successful module loads.
    pub loads: u64,
    /// Successful module unloads.
    pub unloads: u64,
    /// Failed module load attempts (including signature and quota rejects).
    pub failed_loads: u64,
    /// Failed module unload attempts.
    pub failed_unloads: u64,
    /// Unload attempts rejected because references were still held.
    pub busy_unloads: u64,
    /// Load attempts rejected by signature or key policy.
    pub rejected_signatures: u64,
    /// Load attempts rejected by quotas.
    pub quota_rejections: u64,
    /// Modules currently active in the manager.
    pub active_modules: usize,
    /// Image pages currently mapped by active modules.
    pub active_pages: usize,
    /// Highest observed `active_modules`.
    pub peak_modules: usize,
    /// Highest observed `active_pages`.
    pub peak_pages: usize,
}

impl fmt::Display for KmaStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "loads={} unloads={} failed_loads={} failed_unloads={} busy_unloads={} \
             rejected_signatures={} quota_rejections={} active_modules={} active_pages={} \
             peak_modules={} peak_pages={}",
            self.loads,
            self.unloads,
            self.failed_loads,
            self.failed_unloads,
            self.busy_unloads,
            self.rejected_signatures,
            self.quota_rejections,
            self.active_modules,
            self.active_pages,
            self.peak_modules,
            self.peak_pages
        )
    }
}

impl KmaStats {
    /// Writes a single log line body with all counters.
    pub fn write_report(&self, writer: &mut impl fmt::Write) -> fmt::Result {
        write!(writer, "{self}")
    }

    pub(crate) fn note_active(&mut self, modules: usize, pages: usize) {
        self.active_modules = modules;
        self.active_pages = pages;
        if modules > self.peak_modules {
            self.peak_modules = modules;
        }
        if pages > self.peak_pages {
            self.peak_pages = pages;
        }
    }
}

/// One observable loader lifecycle event.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KmaEvent {
    /// A module was mapped, initialized and registered.
    Loaded {
        /// Module name.
        name: String,
        /// Mapped image pages.
        pages: usize,
    },
    /// A module was exited, unmapped and removed.
    Unloaded {
        /// Module name.
        name: String,
        /// Released image pages.
        pages: usize,
    },
    /// A module failed signature or key policy verification.
    SignatureRejected,
    /// A module was rejected by a quota.
    QuotaRejected {
        /// Typed quota error.
        error: KmaQuotaError,
    },
    /// A module load failed for a non-signature, non-quota reason.
    LoadFailed,
    /// Unload was requested while references were still held.
    UnloadBusy {
        /// Module name.
        name: String,
        /// Outstanding references.
        references: u32,
    },
    /// Unload failed after quiescence.
    UnloadFailed {
        /// Module name.
        name: String,
    },
}

impl fmt::Display for KmaEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loaded { name, pages } => {
                write!(f, "loaded name={name} pages={pages}")
            }
            Self::Unloaded { name, pages } => {
                write!(f, "unloaded name={name} pages={pages}")
            }
            Self::SignatureRejected => f.write_str("signature rejected"),
            Self::QuotaRejected { error } => write!(f, "quota rejected: {error}"),
            Self::LoadFailed => f.write_str("load failed"),
            Self::UnloadBusy { name, references } => {
                write!(f, "unload busy name={name} refs={references}")
            }
            Self::UnloadFailed { name } => write!(f, "unload failed name={name}"),
        }
    }
}

/// Bounded ring of recent KMA events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KmaEventLog {
    events: VecDeque<KmaEvent>,
    capacity: usize,
    dropped: u64,
}

impl Default for KmaEventLog {
    fn default() -> Self {
        Self::new()
    }
}

impl KmaEventLog {
    /// Creates an event log with [`KMA_EVENT_LOG_CAPACITY`] slots.
    pub fn new() -> Self {
        Self::with_capacity(KMA_EVENT_LOG_CAPACITY)
    }

    /// Creates an event log with a custom positive capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            events: VecDeque::new(),
            capacity,
            dropped: 0,
        }
    }

    /// Appends one event, dropping the oldest when the ring is full.
    pub(crate) fn push(&mut self, event: KmaEvent) {
        if self.events.len() >= self.capacity {
            self.events.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.events.push_back(event);
    }

    /// Iterates over retained events from oldest to newest.
    pub fn events(&self) -> impl Iterator<Item = &KmaEvent> {
        self.events.iter()
    }

    /// Number of retained events.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Returns whether no event is retained.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Number of events dropped because the ring was full.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Most recent retained event.
    pub fn last(&self) -> Option<&KmaEvent> {
        self.events.back()
    }

    /// Writes every retained event as a `kma: ...` log line.
    pub fn write_log(&self, writer: &mut impl fmt::Write) -> fmt::Result {
        for event in &self.events {
            writeln!(writer, "kma: {event}")?;
        }
        Ok(())
    }
}
