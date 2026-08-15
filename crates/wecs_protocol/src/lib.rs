//! WECS wire formats, version 2: snapshot buffer (host -> guest) and mutation
//! buffer (guest -> host).
//!
//! Design notes:
//! - All integers are little-endian with no alignment guarantees (readers must
//!   treat everything as unaligned);
//! - Row-major layout so buffers are written in a single streaming pass, with
//!   counts back-patched at the end;
//! - Columns are either **fixed-size** (POD components) or **variable-size**
//!   (serialized components — `size == BLOB_SIZE`); variable cells are
//!   length-prefixed. When every column is fixed the reader keeps the O(1)
//!   stride path; any variable column switches it to a one-pass row index.
//! - Shared by host and guest so the two sides can never disagree on format;
//! - Writers are infallible; readers validate everything and return
//!   [`ProtocolError`].
//!
//! Snapshot layout v2:
//! ```text
//! magic:u32  version:u8
//! aux_len:u32  aux[aux_len]                      // frame globals
//! nevents:u32 { event:u32 size:u32 count:u32 payload[count*size] } * nevents
//! ncols:u32  { comp:u32 size:u32 writable:u8 } * ncols
//! count:u32  { entity:u64  cell... } * count
//! //   cell = raw[size]                 for fixed columns
//! //   cell = len:u32 bytes[len]        for variable columns
//! ```
//!
//! Mutation layout v2:
//! ```text
//! magic:u32  version:u8
//! ncols:u32  { comp:u32 size:u32 } * ncols        // writable columns only
//! count:u32  { entity:u64  cell... } * count      // rows that need write-back
//! ninserts:u32 { entity:u64 comp:u32 len:u32 bytes[len] } * ninserts
//! nremoves:u32 { entity:u64 comp:u32 } * nremoves
//! ndespawns:u32  entity:u64 * ndespawns
//! nemits:u32  { event:u32 len:u32 bytes[len] } * nemits
//! ```

use core::fmt;

pub const MAGIC: u32 = 0x5745_4353; // "WECS"
pub const VERSION: u8 = 2;

/// Sentinel `size` marking a variable-length (serialized) column.
pub const BLOB_SIZE: u32 = u32::MAX;

/// Errors produced while parsing a buffer. Writers cannot fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    BadMagic,
    UnsupportedVersion(u8),
    Truncated(&'static str),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => write!(f, "bad magic"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported protocol version {v}"),
            Self::Truncated(section) => write!(f, "buffer truncated in section `{section}`"),
        }
    }
}

impl std::error::Error for ProtocolError {}

type Result<T> = core::result::Result<T, ProtocolError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnDesc {
    pub comp: u32,
    /// Fixed byte size, or [`BLOB_SIZE`] for variable-length cells.
    pub size: u32,
    pub writable: bool,
}

impl ColumnDesc {
    pub fn is_var(&self) -> bool {
        self.size == BLOB_SIZE
    }
}

/// A block of events of one type inside a snapshot.
#[derive(Clone, Copy, Debug)]
pub struct EventBlock<'a> {
    pub event: u32,
    pub size: u32,
    pub count: u32,
    payload: &'a [u8],
}

impl<'a> EventBlock<'a> {
    /// Payload of event `i` (exactly `size` bytes).
    #[inline]
    pub fn payload(&self, i: usize) -> &'a [u8] {
        let sz = self.size as usize;
        &self.payload[i * sz..(i + 1) * sz]
    }
}

/// A component insert requested by the guest.
#[derive(Clone, Copy, Debug)]
pub struct InsertOp<'a> {
    pub entity: u64,
    pub comp: u32,
    pub bytes: &'a [u8],
}

/// An event emitted by the guest.
#[derive(Clone, Copy, Debug)]
pub struct EmitOp<'a> {
    pub event: u32,
    pub bytes: &'a [u8],
}

// ---------- Cursor: unaligned little-endian reads with bounds checks ----------

struct Cursor<'a> {
    buf: &'a [u8],
    off: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, off: 0 }
    }

    fn bytes(&mut self, n: usize, section: &'static str) -> Result<&'a [u8]> {
        let end = self.off.checked_add(n).ok_or(ProtocolError::Truncated(section))?;
        let s = self.buf.get(self.off..end).ok_or(ProtocolError::Truncated(section))?;
        self.off = end;
        Ok(s)
    }

    fn u8(&mut self, section: &'static str) -> Result<u8> {
        Ok(self.bytes(1, section)?[0])
    }

    fn u32(&mut self, section: &'static str) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4, section)?.try_into().expect("length checked")))
    }

    fn u64(&mut self, section: &'static str) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(8, section)?.try_into().expect("length checked")))
    }
}

#[inline]
pub fn read_f32(bytes: &[u8]) -> f32 {
    f32::from_le_bytes(bytes[..4].try_into().expect("need 4 bytes"))
}

#[inline]
pub fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().expect("need 4 bytes"))
}

#[inline]
pub fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().expect("need 8 bytes"))
}

fn header(buf: &mut Vec<u8>) {
    buf.extend_from_slice(&MAGIC.to_le_bytes());
    buf.push(VERSION);
}

fn check_header(c: &mut Cursor<'_>) -> Result<()> {
    if c.u32("header")? != MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    match c.u8("header")? {
        VERSION => Ok(()),
        v => Err(ProtocolError::UnsupportedVersion(v)),
    }
}

/// Back-patch a u32 counter written earlier at `pos`.
fn patch_u32(buf: &mut [u8], pos: usize, value: u32) {
    buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
}

// ---------- shared row-section reader ----------

/// Parsed row section: entities plus per-row/column cell resolution, fast
/// stride path when every column is fixed.
#[derive(Debug)]
struct Rows {
    cols: Vec<ColumnDesc>,
    count: u32,
    rows_off: usize,
    /// Fixed stride (all-fixed fast path), or per-row offsets (variable path).
    stride: Option<usize>,
    /// All-fixed fast path: per-column offset within a row payload.
    col_offsets: Vec<usize>,
    row_offsets: Vec<usize>,
}

impl Rows {
    fn parse(c: &mut Cursor<'_>, cols: Vec<ColumnDesc>, section: &'static str) -> Result<Self> {
        let count = c.u32(section)?;
        let rows_off = c.off;
        let all_fixed = cols.iter().all(|col| !col.is_var());
        if all_fixed {
            let mut col_offsets = Vec::with_capacity(cols.len());
            let mut acc = 0usize;
            for col in &cols {
                col_offsets.push(acc);
                acc += col.size as usize;
            }
            let stride = 8 + acc;
            c.bytes(count as usize * stride, section)?;
            return Ok(Self {
                cols,
                count,
                rows_off,
                stride: Some(stride),
                col_offsets,
                row_offsets: vec![],
            });
        }
        // Variable path: one scan to index row starts.
        let mut row_offsets = Vec::with_capacity(count as usize);
        for _ in 0..count {
            row_offsets.push(c.off);
            c.bytes(8, section)?; // entity
            for col in &cols {
                if col.is_var() {
                    let len = c.u32(section)? as usize;
                    c.bytes(len, section)?;
                } else {
                    c.bytes(col.size as usize, section)?;
                }
            }
        }
        Ok(Self { cols, count, rows_off, stride: None, col_offsets: vec![], row_offsets })
    }

    fn row_start(&self, i: usize) -> usize {
        match self.stride {
            Some(s) => self.rows_off + i * s,
            None => self.row_offsets[i],
        }
    }

    fn entity(&self, buf: &[u8], i: usize) -> u64 {
        read_u64(&buf[self.row_start(i)..])
    }

    /// Cell bytes for `(row, column)`: O(1) when every column is fixed,
    /// otherwise a short walk over the row (ncols is small).
    fn cell<'a>(&self, buf: &'a [u8], row: usize, col_idx: usize) -> &'a [u8] {
        if self.stride.is_some() {
            let off = self.row_start(row) + 8 + self.col_offsets[col_idx];
            return &buf[off..off + self.cols[col_idx].size as usize];
        }
        let mut off = self.row_start(row) + 8;
        for (ci, col) in self.cols.iter().enumerate() {
            if col.is_var() {
                let len = read_u32(&buf[off..]) as usize;
                off += 4;
                if ci == col_idx {
                    return &buf[off..off + len];
                }
                off += len;
            } else {
                let sz = col.size as usize;
                if ci == col_idx {
                    return &buf[off..off + sz];
                }
                off += sz;
            }
        }
        panic!("column index {col_idx} out of range");
    }
}

/// Append one cell to a row being written.
fn write_cell(buf: &mut Vec<u8>, desc: &ColumnDesc, bytes: &[u8]) {
    if desc.is_var() {
        buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    } else {
        debug_assert_eq!(bytes.len(), desc.size as usize, "fixed cell size mismatch");
    }
    buf.extend_from_slice(bytes);
}

// ---------- Snapshot: writer (host side) ----------
//
// Phased by type: `SnapshotBuilder` (events phase) -> `SnapshotRowsBuilder`
// (rows phase) -> `finish()`.

pub struct SnapshotBuilder {
    buf: Vec<u8>,
    nevents_pos: usize,
    nevents: u32,
}

impl SnapshotBuilder {
    pub fn new(aux: &[u8]) -> Self {
        let mut buf = Vec::with_capacity(64 + aux.len());
        header(&mut buf);
        buf.extend_from_slice(&(aux.len() as u32).to_le_bytes());
        buf.extend_from_slice(aux);
        let nevents_pos = buf.len();
        buf.extend_from_slice(&0u32.to_le_bytes());
        Self { buf, nevents_pos, nevents: 0 }
    }

    /// Append one block of `count` events of one type; `payload` must be
    /// exactly `count * size` bytes.
    pub fn event_block(&mut self, event: u32, size: u32, count: u32, payload: &[u8]) {
        debug_assert_eq!(payload.len(), (count * size) as usize);
        self.buf.extend_from_slice(&event.to_le_bytes());
        self.buf.extend_from_slice(&size.to_le_bytes());
        self.buf.extend_from_slice(&count.to_le_bytes());
        self.buf.extend_from_slice(payload);
        self.nevents += 1;
    }

    /// Close the events section and start the column/row section.
    pub fn columns(mut self, cols: &[ColumnDesc]) -> SnapshotRowsBuilder {
        patch_u32(&mut self.buf, self.nevents_pos, self.nevents);
        self.buf.extend_from_slice(&(cols.len() as u32).to_le_bytes());
        for c in cols {
            self.buf.extend_from_slice(&c.comp.to_le_bytes());
            self.buf.extend_from_slice(&c.size.to_le_bytes());
            self.buf.push(c.writable as u8);
        }
        let count_pos = self.buf.len();
        self.buf.extend_from_slice(&0u32.to_le_bytes());
        SnapshotRowsBuilder { buf: self.buf, cols: cols.to_vec(), count_pos, count: 0, col_cursor: 0 }
    }
}

pub struct SnapshotRowsBuilder {
    buf: Vec<u8>,
    cols: Vec<ColumnDesc>,
    count_pos: usize,
    count: u32,
    col_cursor: usize,
}

impl SnapshotRowsBuilder {
    /// Reserve capacity for `rows` rows of roughly `row_size` payload bytes.
    pub fn reserve_rows(&mut self, rows: usize, row_size: usize) {
        self.buf.reserve(rows * (8 + row_size));
    }

    #[inline]
    pub fn begin_row(&mut self, entity: u64) {
        debug_assert!(self.col_cursor == 0 || self.col_cursor == self.cols.len());
        self.buf.extend_from_slice(&entity.to_le_bytes());
        self.count += 1;
        self.col_cursor = 0;
    }

    /// Push the next cell of the current row (columns in declaration order;
    /// variable columns are length-prefixed automatically).
    #[inline]
    pub fn push_col(&mut self, bytes: &[u8]) {
        let desc = self.cols[self.col_cursor];
        write_cell(&mut self.buf, &desc, bytes);
        self.col_cursor += 1;
    }

    pub fn finish(mut self) -> Vec<u8> {
        patch_u32(&mut self.buf, self.count_pos, self.count);
        self.buf
    }
}

// ---------- Snapshot: reader (guest side) ----------

#[derive(Debug)]
pub struct SnapshotView<'a> {
    buf: &'a [u8],
    pub aux: &'a [u8],
    pub events: Vec<EventBlock<'a>>,
    rows: Rows,
}

impl<'a> SnapshotView<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self> {
        let mut c = Cursor::new(buf);
        check_header(&mut c)?;

        let aux_len = c.u32("aux")? as usize;
        let aux = c.bytes(aux_len, "aux")?;

        let nevents = c.u32("events")?;
        let mut events = Vec::with_capacity(nevents as usize);
        for _ in 0..nevents {
            let event = c.u32("events")?;
            let size = c.u32("events")?;
            let count = c.u32("events")?;
            let payload = c.bytes((size as usize) * (count as usize), "events")?;
            events.push(EventBlock { event, size, count, payload });
        }

        let ncols = c.u32("columns")? as usize;
        let mut cols = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            let comp = c.u32("columns")?;
            let size = c.u32("columns")?;
            let writable = c.u8("columns")? != 0;
            cols.push(ColumnDesc { comp, size, writable });
        }
        let rows = Rows::parse(&mut c, cols, "rows")?;

        Ok(Self { buf, aux, events, rows })
    }

    pub fn cols(&self) -> &[ColumnDesc] {
        &self.rows.cols
    }

    pub fn count(&self) -> u32 {
        self.rows.count
    }

    #[inline]
    pub fn entity(&self, row: usize) -> u64 {
        self.rows.entity(self.buf, row)
    }

    /// Cell bytes for `(row, column index)`.
    #[inline]
    pub fn cell(&self, row: usize, col_idx: usize) -> &'a [u8] {
        self.rows.cell(self.buf, row, col_idx)
    }

    /// Index of the column carrying component `comp`, if present.
    pub fn col_index(&self, comp: u32) -> Option<usize> {
        self.rows.cols.iter().position(|c| c.comp == comp)
    }
}

// ---------- Mutation buffer: writer (guest side) ----------

pub struct MutationBuilder {
    buf: Vec<u8>,
    cols: Vec<ColumnDesc>,
    count_pos: usize,
    count: u32,
    col_cursor: usize,
    inserts: Vec<u8>,
    ninserts: u32,
    removes: Vec<u8>,
    nremoves: u32,
    despawns: Vec<u64>,
    emits: Vec<u8>,
    nemits: u32,
}

impl MutationBuilder {
    /// `cols`: writable columns only, as `(comp, size)` (size may be
    /// [`BLOB_SIZE`]); their order defines the in-row cell order.
    pub fn new(cols: &[(u32, u32)]) -> Self {
        let mut buf = Vec::new();
        header(&mut buf);
        buf.extend_from_slice(&(cols.len() as u32).to_le_bytes());
        for (comp, size) in cols {
            buf.extend_from_slice(&comp.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
        }
        let count_pos = buf.len();
        buf.extend_from_slice(&0u32.to_le_bytes());
        Self {
            buf,
            cols: cols
                .iter()
                .map(|&(comp, size)| ColumnDesc { comp, size, writable: true })
                .collect(),
            count_pos,
            count: 0,
            col_cursor: 0,
            inserts: Vec::new(),
            ninserts: 0,
            removes: Vec::new(),
            nremoves: 0,
            despawns: Vec::new(),
            emits: Vec::new(),
            nemits: 0,
        }
    }

    pub fn reserve_rows(&mut self, rows: usize, row_size: usize) {
        self.buf.reserve(rows * (8 + row_size));
    }

    #[inline]
    pub fn begin_row(&mut self, entity: u64) {
        self.buf.extend_from_slice(&entity.to_le_bytes());
        self.count += 1;
        self.col_cursor = 0;
    }

    #[inline]
    pub fn push_col(&mut self, bytes: &[u8]) {
        let desc = self.cols[self.col_cursor];
        write_cell(&mut self.buf, &desc, bytes);
        self.col_cursor += 1;
    }

    pub fn insert(&mut self, entity: u64, comp: u32, bytes: &[u8]) {
        self.inserts.extend_from_slice(&entity.to_le_bytes());
        self.inserts.extend_from_slice(&comp.to_le_bytes());
        self.inserts.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        self.inserts.extend_from_slice(bytes);
        self.ninserts += 1;
    }

    pub fn remove(&mut self, entity: u64, comp: u32) {
        self.removes.extend_from_slice(&entity.to_le_bytes());
        self.removes.extend_from_slice(&comp.to_le_bytes());
        self.nremoves += 1;
    }

    #[inline]
    pub fn despawn(&mut self, entity: u64) {
        self.despawns.push(entity);
    }

    pub fn emit(&mut self, event: u32, bytes: &[u8]) {
        self.emits.extend_from_slice(&event.to_le_bytes());
        self.emits.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        self.emits.extend_from_slice(bytes);
        self.nemits += 1;
    }

    pub fn finish(mut self) -> Vec<u8> {
        patch_u32(&mut self.buf, self.count_pos, self.count);
        self.buf.extend_from_slice(&self.ninserts.to_le_bytes());
        self.buf.extend_from_slice(&self.inserts);
        self.buf.extend_from_slice(&self.nremoves.to_le_bytes());
        self.buf.extend_from_slice(&self.removes);
        self.buf.extend_from_slice(&(self.despawns.len() as u32).to_le_bytes());
        for e in &self.despawns {
            self.buf.extend_from_slice(&e.to_le_bytes());
        }
        self.buf.extend_from_slice(&self.nemits.to_le_bytes());
        self.buf.extend_from_slice(&self.emits);
        self.buf
    }
}

// ---------- Mutation buffer: reader (host side) ----------

#[derive(Debug)]
pub struct MutationView<'a> {
    buf: &'a [u8],
    rows: Rows,
    pub inserts: Vec<InsertOp<'a>>,
    pub removes: Vec<(u64, u32)>,
    pub despawns: Vec<u64>,
    pub emits: Vec<EmitOp<'a>>,
}

impl<'a> MutationView<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self> {
        let mut c = Cursor::new(buf);
        check_header(&mut c)?;

        let ncols = c.u32("columns")? as usize;
        let mut cols = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            let comp = c.u32("columns")?;
            let size = c.u32("columns")?;
            cols.push(ColumnDesc { comp, size, writable: true });
        }
        let rows = Rows::parse(&mut c, cols, "rows")?;

        let ninserts = c.u32("inserts")?;
        let mut inserts = Vec::with_capacity(ninserts as usize);
        for _ in 0..ninserts {
            let entity = c.u64("inserts")?;
            let comp = c.u32("inserts")?;
            let len = c.u32("inserts")? as usize;
            let bytes = c.bytes(len, "inserts")?;
            inserts.push(InsertOp { entity, comp, bytes });
        }

        let nremoves = c.u32("removes")?;
        let mut removes = Vec::with_capacity(nremoves as usize);
        for _ in 0..nremoves {
            let entity = c.u64("removes")?;
            let comp = c.u32("removes")?;
            removes.push((entity, comp));
        }

        let ndespawns = c.u32("despawns")?;
        let mut despawns = Vec::with_capacity(ndespawns as usize);
        for _ in 0..ndespawns {
            despawns.push(c.u64("despawns")?);
        }

        let nemits = c.u32("emits")?;
        let mut emits = Vec::with_capacity(nemits as usize);
        for _ in 0..nemits {
            let event = c.u32("emits")?;
            let len = c.u32("emits")? as usize;
            let bytes = c.bytes(len, "emits")?;
            emits.push(EmitOp { event, bytes });
        }

        Ok(Self { buf, rows, inserts, removes, despawns, emits })
    }

    pub fn cols(&self) -> &[ColumnDesc] {
        &self.rows.cols
    }

    pub fn count(&self) -> u32 {
        self.rows.count
    }

    #[inline]
    pub fn entity(&self, row: usize) -> u64 {
        self.rows.entity(self.buf, row)
    }

    #[inline]
    pub fn cell(&self, row: usize, col_idx: usize) -> &'a [u8] {
        self.rows.cell(self.buf, row, col_idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_roundtrip_with_events() {
        let mut b = SnapshotBuilder::new(&1.0f32.to_le_bytes());
        b.event_block(7, 4, 2, &[1, 0, 0, 0, 2, 0, 0, 0]);
        let cols = [
            ColumnDesc { comp: 0, size: 8, writable: true },
            ColumnDesc { comp: 1, size: 4, writable: false },
        ];
        let mut rows = b.columns(&cols);
        rows.begin_row(42);
        rows.push_col(&[1, 2, 3, 4, 5, 6, 7, 8]);
        rows.push_col(&[9, 10, 11, 12]);
        let buf = rows.finish();

        let v = SnapshotView::parse(&buf).unwrap();
        assert_eq!(read_f32(v.aux), 1.0);
        assert_eq!(v.events.len(), 1);
        assert_eq!(v.events[0].payload(1), &[2, 0, 0, 0]);
        assert_eq!(v.count(), 1);
        assert_eq!(v.entity(0), 42);
        assert_eq!(v.cell(0, 0), &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(v.cell(0, 1), &[9, 10, 11, 12]);
        assert_eq!(v.col_index(1), Some(1));
    }

    #[test]
    fn variable_columns_roundtrip() {
        let cols = [
            ColumnDesc { comp: 0, size: 4, writable: false },
            ColumnDesc { comp: 1, size: BLOB_SIZE, writable: true },
            ColumnDesc { comp: 2, size: BLOB_SIZE, writable: false },
        ];
        let b = SnapshotBuilder::new(&[]);
        let mut rows = b.columns(&cols);
        rows.begin_row(1);
        rows.push_col(&[1, 1, 1, 1]);
        rows.push_col(b"hello, vec!");
        rows.push_col(b"");
        rows.begin_row(2);
        rows.push_col(&[2, 2, 2, 2]);
        rows.push_col(b"x");
        rows.push_col(b"map data here");
        let buf = rows.finish();

        let v = SnapshotView::parse(&buf).unwrap();
        assert_eq!(v.count(), 2);
        assert_eq!(v.entity(0), 1);
        assert_eq!(v.cell(0, 1), b"hello, vec!");
        assert_eq!(v.cell(0, 2), b"");
        assert_eq!(v.entity(1), 2);
        assert_eq!(v.cell(1, 0), &[2, 2, 2, 2]);
        assert_eq!(v.cell(1, 2), b"map data here");

        // Mutation side with a variable writable column.
        let mut m = MutationBuilder::new(&[(1, BLOB_SIZE)]);
        m.begin_row(1);
        m.push_col(b"much longer payload than before");
        let mbuf = m.finish();
        let mv = MutationView::parse(&mbuf).unwrap();
        assert_eq!(mv.count(), 1);
        assert_eq!(mv.cell(0, 0), b"much longer payload than before");
    }

    #[test]
    fn mutation_roundtrip_all_sections() {
        let mut m = MutationBuilder::new(&[(0, 8)]);
        m.begin_row(7);
        m.push_col(&[1; 8]);
        m.insert(8, 2, &[5; 4]);
        m.remove(9, 1);
        m.despawn(99);
        m.emit(3, &[6; 4]);
        let buf = m.finish();

        let v = MutationView::parse(&buf).unwrap();
        assert_eq!(v.count(), 1);
        assert_eq!(v.entity(0), 7);
        assert_eq!(v.cell(0, 0), &[1; 8]);
        assert_eq!(v.inserts.len(), 1);
        assert_eq!(v.inserts[0].bytes, &[5; 4]);
        assert_eq!(v.removes, vec![(9, 1)]);
        assert_eq!(v.despawns, vec![99]);
        assert_eq!(v.emits[0].event, 3);
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(SnapshotView::parse(&[]).unwrap_err(), ProtocolError::Truncated("header"));
        assert_eq!(SnapshotView::parse(&[0, 0, 0, 0, 2]).unwrap_err(), ProtocolError::BadMagic);
        let mut ok = SnapshotBuilder::new(&[]).columns(&[]).finish();
        ok[4] = 99; // corrupt version
        assert_eq!(SnapshotView::parse(&ok).unwrap_err(), ProtocolError::UnsupportedVersion(99));

        // Truncated variable cell.
        let cols = [ColumnDesc { comp: 0, size: BLOB_SIZE, writable: false }];
        let b = SnapshotBuilder::new(&[]);
        let mut rows = b.columns(&cols);
        rows.begin_row(1);
        rows.push_col(b"abcdef");
        let mut buf = rows.finish();
        buf.truncate(buf.len() - 3);
        assert!(SnapshotView::parse(&buf).is_err());
    }
}
