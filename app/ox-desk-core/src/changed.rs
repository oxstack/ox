//! Visible surfaces affected by one drain of a profile's inbox.
#[derive(Default, Debug)]
pub struct Changed {
    bits: u32,
    transcripts: Vec<String>,
    /// Threads whose transcript changed in a way that may also affect their
    /// `SessionView` (turn state, error, access, options, capabilities, etc.).
    /// Pure streaming content/usage/review updates mark `transcripts` only.
    session_rows: Vec<String>,
    /// Threads whose single-row catalog metadata changed (title, preview,
    /// unread, status, updated_at) without altering the set of catalog rows.
    /// Allows host projection to update only those `SessionView`s in O(1)
    /// while still notifying catalog/sidebar views.
    catalog_rows: Vec<String>,
    replaced: Vec<String>,
}
impl Changed {
    pub const THREADS: u32 = 1;
    pub const ASK: u32 = 1 << 1;
    pub const CONNECTION: u32 = 1 << 2;
    pub const NOTICE: u32 = 1 << 3;
    pub const DRAFT: u32 = 1 << 4;
    pub const GIT_DIFF: u32 = 1 << 5;
    pub const PLANNER: u32 = 1 << 6;
    pub const PORTABLE_TASK: u32 = 1 << 7;
    pub fn mark(&mut self, bits: u32) {
        self.bits |= bits;
    }
    /// Mark a thread's transcript dirty and also request a `SessionView` check.
    pub fn transcript(&mut self, id: &str) {
        self.transcript_content(id);
        if !self.session_rows.iter().any(|t| t == id) {
            self.session_rows.push(id.to_owned());
        }
    }
    /// Mark only a thread's transcript content dirty (e.g., streaming text/tool
    /// deltas, token usage, or turn reviews) without rebuilding `SessionView`.
    pub fn transcript_content(&mut self, id: &str) {
        if !self.transcripts.iter().any(|t| t == id) {
            self.transcripts.push(id.to_owned());
        }
    }
    /// Mark a single thread's catalog metadata dirty (title, preview, unread,
    /// status, etc.) without forcing a full-catalog `SessionView` rebuild.
    pub fn catalog_row(&mut self, id: &str) {
        if !self.catalog_rows.iter().any(|t| t == id) {
            self.catalog_rows.push(id.to_owned());
        }
    }
    /// All item revisions restart when a reader replaces an existing history.
    pub(crate) fn replace_transcript(&mut self, id: &str) {
        self.transcript(id);
        if !self.replaced.iter().any(|t| t == id) {
            self.replaced.push(id.to_owned());
        }
    }
    pub fn replaced_threads(&self) -> &[String] {
        &self.replaced
    }
    pub fn session_row_dirty(&self, id: &str) -> bool {
        self.session_rows.iter().any(|t| t == id)
    }
    pub fn dirty_catalog_rows(&self) -> &[String] {
        &self.catalog_rows
    }
    pub fn catalog_row_dirty(&self, id: &str) -> bool {
        self.catalog_rows.iter().any(|t| t == id)
    }
    pub fn merge(&mut self, other: Changed) {
        self.bits |= other.bits;
        for id in other.replaced {
            self.replace_transcript(&id);
        }
        for id in other.session_rows {
            self.transcript(&id);
        }
        for id in other.transcripts {
            self.transcript_content(&id);
        }
        for id in other.catalog_rows {
            self.catalog_row(&id);
        }
    }
    pub fn dirty_threads(&self) -> &[String] {
        &self.transcripts
    }
    pub fn surfaces(&self) -> u32 {
        self.bits
    }
    /// Whether a broad catalog/session refresh is needed (all `SessionView`s
    /// may have changed, not just individual rows in `dirty_catalog_rows`).
    /// `Changed::ASK` only affects the specific threads whose asks changed, so
    /// projection updates those rows individually in O(1).
    pub fn affects_all_sessions(&self) -> bool {
        self.bits & (Self::THREADS | Self::CONNECTION) != 0
    }
    pub fn affects_catalog(&self) -> bool {
        self.affects_all_sessions() || self.bits & Self::ASK != 0 || !self.catalog_rows.is_empty()
    }
    pub fn affects_view(&self, selected: Option<&str>) -> bool {
        self.bits != 0
            || !self.catalog_rows.is_empty()
            || selected.is_some_and(|id| self.transcripts.iter().any(|t| t == id))
    }
}
