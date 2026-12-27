use std::sync::{Arc, Mutex};

use parquet::basic::{Compression, ZstdLevel};
use parquet::data_type::{ByteArray, ByteArrayType, Int32Type};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::file::writer::SerializedFileWriter;
use parquet::record::{Field, Row};
use parquet::schema::parser::parse_message_type;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{PackError, PResult};

const VEC_SCHEMA: &str = r#"message memtrace_vectors {
  REQUIRED BYTE_ARRAY source_item_id (UTF8);
  REQUIRED BYTE_ARRAY rep_kind (UTF8);
  REQUIRED BYTE_ARRAY source_item_kind (UTF8);
  REQUIRED BYTE_ARRAY model_fingerprint (UTF8);
  REQUIRED INT32 dim;
  REQUIRED BYTE_ARRAY values;
}"#;

const ROW_GROUP_SIZE: usize = 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorRow {
    pub source_item_id: Uuid,
    pub rep_kind: String,
    pub source_item_kind: String,
    pub model_fingerprint: String,
    pub dim: i32,
    pub values: Vec<f32>,
}

#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut v = self.0.lock().map_err(|_| std::io::Error::other("mutex poisoned"))?;
        v.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Streaming vector parquet writer: buffers at most ROW_GROUP_SIZE rows per row group,
/// compresses pages with ZSTD (standard Parquet codec), and returns the underlying buffer
/// without an extra full-buffer clone on finish.
pub struct ParquetVectorBatchWriter {
    buf: SharedBuf,
    writer: Option<SerializedFileWriter<SharedBuf>>,
    pending: Vec<VectorRow>,
    total: usize,
}

impl ParquetVectorBatchWriter {
    pub fn new() -> PResult<Self> {
        let schema = parse_message_type(VEC_SCHEMA).map_err(|e| PackError::internal(format!("parquet schema error: {e}")))?;
        let props = WriterProperties::builder().set_compression(Compression::ZSTD(ZstdLevel::default())).build();
        let buf = SharedBuf::default();
        let writer = SerializedFileWriter::new(buf.clone(), Arc::new(schema), Arc::new(props))
            .map_err(|e| PackError::internal(format!("parquet writer init: {e}")))?;
        Ok(Self { buf, writer: Some(writer), pending: Vec::with_capacity(ROW_GROUP_SIZE), total: 0 })
    }

    pub fn push(&mut self, row: VectorRow) -> PResult<()> {
        self.pending.push(row);
        self.total += 1;
        if self.pending.len() >= ROW_GROUP_SIZE {
            self.flush_pending()?;
        }
        Ok(())
    }

    pub fn row_count(&self) -> usize {
        self.total
    }

    fn flush_pending(&mut self) -> PResult<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let col_str = |vals: Vec<Vec<u8>>| -> Vec<ByteArray> { vals.into_iter().map(ByteArray::from).collect() };
        let c0 = col_str(self.pending.iter().map(|r| r.source_item_id.to_string().into_bytes()).collect());
        let c1 = col_str(self.pending.iter().map(|r| r.rep_kind.clone().into_bytes()).collect());
        let c2 = col_str(self.pending.iter().map(|r| r.source_item_kind.clone().into_bytes()).collect());
        let c3 = col_str(self.pending.iter().map(|r| r.model_fingerprint.clone().into_bytes()).collect());
        let c4: Vec<i32> = self.pending.iter().map(|r| r.dim).collect();
        let c5: Vec<ByteArray> = self.pending.iter().map(|r| {
            let mut b = Vec::with_capacity(r.values.len() * 4);
            for f in &r.values {
                b.extend_from_slice(&f.to_le_bytes());
            }
            ByteArray::from(b)
        }).collect();

        {
            let writer = self.writer.as_mut().ok_or_else(|| PackError::internal("parquet writer already finished"))?;
            let mut rg = writer.next_row_group().map_err(|e| PackError::internal(format!("row group: {e}")))?;
            let str_cols = [&c0, &c1, &c2, &c3];
            for data in str_cols {
                let mut col = rg.next_column().map_err(|e| PackError::internal(e.to_string()))?
                    .ok_or_else(|| PackError::internal("missing expected parquet column"))?;
                col.typed::<ByteArrayType>().write_batch(data, None, None).map_err(|e| PackError::internal(e.to_string()))?;
                col.close().map_err(|e| PackError::internal(e.to_string()))?;
            }
            {
                let mut col = rg.next_column().map_err(|e| PackError::internal(e.to_string()))?
                    .ok_or_else(|| PackError::internal("missing dim parquet column"))?;
                col.typed::<Int32Type>().write_batch(&c4, None, None).map_err(|e| PackError::internal(e.to_string()))?;
                col.close().map_err(|e| PackError::internal(e.to_string()))?;
            }
            {
                let mut col = rg.next_column().map_err(|e| PackError::internal(e.to_string()))?
                    .ok_or_else(|| PackError::internal("missing values parquet column"))?;
                col.typed::<ByteArrayType>().write_batch(&c5, None, None).map_err(|e| PackError::internal(e.to_string()))?;
                col.close().map_err(|e| PackError::internal(e.to_string()))?;
            }
            rg.close().map_err(|e| PackError::internal(format!("row group close: {e}")))?;
        }
        drop(c5);
        drop(c4);
        drop(c3);
        drop(c2);
        drop(c1);
        drop(c0);
        self.pending.clear();
        Ok(())
    }

    pub fn finish(mut self) -> PResult<(Vec<u8>, usize)> {
        self.flush_pending()?;
        self.pending.clear();
        if let Some(w) = self.writer.take() {
            w.close().map_err(|e| PackError::internal(format!("parquet close: {e}")))?;
        }
        let arc = std::mem::take(&mut self.buf).0;
        let bytes = match Arc::try_unwrap(arc) {
            Ok(m) => m.into_inner().map_err(|_| PackError::internal("parquet buffer mutex poisoned"))?,
            Err(shared) => shared.lock().map_err(|_| PackError::internal("buffer mutex"))?.clone(),
        };
        Ok((bytes, self.total))
    }
}

pub fn write_vectors_parquet(rows: &[VectorRow]) -> PResult<Vec<u8>> {
    let mut w = ParquetVectorBatchWriter::new()?;
    for r in rows {
        w.push(r.clone())?;
    }
    Ok(w.finish()?.0)
}

fn parse_vector_row(row: Row) -> PResult<VectorRow> {
    let fields: Vec<&Field> = row.get_column_iter().map(|(_, f)| f).collect();
    if fields.len() != 6 {
        return Err(PackError::invalid_params(format!("expected 6 parquet columns, got {}", fields.len())));
    }
    let str_field = |i: usize| -> PResult<String> {
        match fields[i] {
            Field::Str(s) => Ok(s.clone()),
            Field::Bytes(b) => Ok(String::from_utf8_lossy(b.data()).into_owned()),
            _ => Err(PackError::invalid_params(format!("expected BYTE_ARRAY at column {i}"))),
        }
    };
    let id_s = str_field(0)?;
    let rep_kind = str_field(1)?;
    let source_item_kind = str_field(2)?;
    let model_fingerprint = str_field(3)?;
    let dim = match fields[4] {
        Field::Int(d) => *d,
        Field::Long(d) => *d as i32,
        _ => return Err(PackError::invalid_params("expected INT32 dim column")),
    };
    let raw_vals = match fields[5] {
        Field::Bytes(b) => b.data(),
        _ => return Err(PackError::invalid_params("expected BYTE_ARRAY values column")),
    };
    if raw_vals.len() % 4 != 0 {
        return Err(PackError::invalid_params("vector byte length is not multiple of 4 (float32 LE)"));
    }
    let values: Vec<f32> = raw_vals.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
    if dim as usize != values.len() {
        return Err(PackError::invalid_params(format!("dim {dim} does not match {} floats in vector", values.len())));
    }
    let source_item_id = Uuid::parse_str(&id_s).map_err(|_| PackError::invalid_params("invalid source_item_id uuid in parquet"))?;
    Ok(VectorRow { source_item_id, rep_kind, source_item_kind, model_fingerprint, dim, values })
}

pub fn read_vectors_parquet(raw: Vec<u8>) -> PResult<Vec<VectorRow>> {
    let reader = SerializedFileReader::new(bytes::Bytes::from(raw))
        .map_err(|e| PackError::invalid_params(format!("invalid parquet vectors file: {e}")))?;
    let iter = reader.get_row_iter(None).map_err(|e| PackError::invalid_params(format!("parquet row iter: {e}")))?;
    let mut out = Vec::new();
    for r in iter {
        let row = r.map_err(|e| PackError::invalid_params(format!("parquet row read: {e}")))?;
        out.push(parse_vector_row(row)?);
    }
    Ok(out)
}

/// Streams parquet vector rows from a file on disk one row at a time via OS page cache,
/// without loading the parquet file bytes or all rows into heap memory.
pub fn for_each_vector_row_in_file<E, F>(path: &std::path::Path, mut f: F) -> Result<usize, E>
where
    E: From<PackError>,
    F: FnMut(VectorRow) -> Result<(), E>,
{
    let file = std::fs::File::open(path)
        .map_err(|e| E::from(PackError::internal(format!("open parquet {}: {e}", path.display()))))?;
    let reader = SerializedFileReader::new(file)
        .map_err(|e| E::from(PackError::invalid_params(format!("invalid parquet vectors file: {e}"))))?;
    let iter = reader.get_row_iter(None).map_err(|e| E::from(PackError::invalid_params(format!("parquet row iter: {e}"))))?;
    let mut n = 0usize;
    for r in iter {
        let row = r.map_err(|e| E::from(PackError::invalid_params(format!("parquet row read: {e}"))))?;
        let vr = parse_vector_row(row).map_err(E::from)?;
        f(vr)?;
        n += 1;
    }
    Ok(n)
}
