use std::sync::{Arc, Mutex};

use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType, Int32Type};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::file::writer::SerializedFileWriter;
use parquet::record::Field;
use parquet::schema::parser::parse_message_type;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{MResult, StoreError};

const VEC_SCHEMA: &str = r#"message memtrace_vectors {
  REQUIRED BYTE_ARRAY source_item_id (UTF8);
  REQUIRED BYTE_ARRAY rep_kind (UTF8);
  REQUIRED BYTE_ARRAY source_item_kind (UTF8);
  REQUIRED BYTE_ARRAY model_fingerprint (UTF8);
  REQUIRED INT32 dim;
  REQUIRED BYTE_ARRAY values;
}"#;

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

pub fn write_vectors_parquet(rows: &[VectorRow]) -> MResult<Vec<u8>> {
    let schema = parse_message_type(VEC_SCHEMA).map_err(|e| StoreError::internal(format!("parquet schema error: {e}")))?;
    let props = WriterProperties::builder().set_compression(Compression::UNCOMPRESSED).build();
    let buf = SharedBuf::default();
    let buf_out = buf.clone();

    let mut writer = SerializedFileWriter::new(buf, Arc::new(schema), Arc::new(props))
        .map_err(|e| StoreError::internal(format!("parquet writer init: {e}")))?;
    let mut rg = writer.next_row_group().map_err(|e| StoreError::internal(format!("row group: {e}")))?;

    let col_str = |vals: Vec<Vec<u8>>| -> Vec<ByteArray> { vals.into_iter().map(ByteArray::from).collect() };

    let c0 = col_str(rows.iter().map(|r| r.source_item_id.to_string().into_bytes()).collect());
    let c1 = col_str(rows.iter().map(|r| r.rep_kind.clone().into_bytes()).collect());
    let c2 = col_str(rows.iter().map(|r| r.source_item_kind.clone().into_bytes()).collect());
    let c3 = col_str(rows.iter().map(|r| r.model_fingerprint.clone().into_bytes()).collect());
    let c4: Vec<i32> = rows.iter().map(|r| r.dim).collect();
    let c5: Vec<ByteArray> = rows.iter().map(|r| {
        let mut b = Vec::with_capacity(r.values.len() * 4);
        for f in &r.values {
            b.extend_from_slice(&f.to_le_bytes());
        }
        ByteArray::from(b)
    }).collect();

    // Columns must be written strictly in schema order (0,1,2,3,4,5).
    let str_cols = [c0, c1, c2, c3];
    for data in str_cols {
        let mut col = rg.next_column().map_err(|e| StoreError::internal(e.to_string()))?
            .ok_or_else(|| StoreError::internal("missing expected parquet column"))?;
        col.typed::<ByteArrayType>().write_batch(&data, None, None).map_err(|e| StoreError::internal(e.to_string()))?;
        col.close().map_err(|e| StoreError::internal(e.to_string()))?;
    }
    {
        let mut col = rg.next_column().map_err(|e| StoreError::internal(e.to_string()))?
            .ok_or_else(|| StoreError::internal("missing dim parquet column"))?;
        col.typed::<Int32Type>().write_batch(&c4, None, None).map_err(|e| StoreError::internal(e.to_string()))?;
        col.close().map_err(|e| StoreError::internal(e.to_string()))?;
    }
    {
        let mut col = rg.next_column().map_err(|e| StoreError::internal(e.to_string()))?
            .ok_or_else(|| StoreError::internal("missing values parquet column"))?;
        col.typed::<ByteArrayType>().write_batch(&c5, None, None).map_err(|e| StoreError::internal(e.to_string()))?;
        col.close().map_err(|e| StoreError::internal(e.to_string()))?;
    }

    rg.close().map_err(|e| StoreError::internal(format!("row group close: {e}")))?;
    writer.close().map_err(|e| StoreError::internal(format!("parquet close: {e}")))?;
    let bytes = buf_out.0.lock().map_err(|_| StoreError::internal("buffer mutex"))?.clone();
    Ok(bytes)
}

pub fn read_vectors_parquet(raw: Vec<u8>) -> MResult<Vec<VectorRow>> {
    let reader = SerializedFileReader::new(bytes::Bytes::from(raw))
        .map_err(|e| StoreError::invalid_params(format!("invalid parquet vectors file: {e}")))?;
    let iter = reader.get_row_iter(None).map_err(|e| StoreError::invalid_params(format!("parquet row iter: {e}")))?;
    let mut out = Vec::new();
    for r in iter {
        let row = r.map_err(|e| StoreError::invalid_params(format!("parquet row read: {e}")))?;
        let fields: Vec<Field> = row.get_column_iter().map(|(_, f)| f.clone()).collect();
        if fields.len() != 6 {
            return Err(StoreError::invalid_params(format!("expected 6 parquet columns, got {}", fields.len())));
        }
        let str_field = |i: usize| -> MResult<String> {
            match &fields[i] {
                Field::Str(s) => Ok(s.clone()),
                Field::Bytes(b) => Ok(String::from_utf8_lossy(b.data()).into_owned()),
                _ => Err(StoreError::invalid_params(format!("expected BYTE_ARRAY at column {i}"))),
            }
        };
        let id_s = str_field(0)?;
        let rep_kind = str_field(1)?;
        let source_item_kind = str_field(2)?;
        let model_fingerprint = str_field(3)?;
        let dim = match &fields[4] {
            Field::Int(d) => *d,
            Field::Long(d) => *d as i32,
            _ => return Err(StoreError::invalid_params("expected INT32 dim column")),
        };
        let raw_vals = match &fields[5] {
            Field::Bytes(b) => b.data(),
            _ => return Err(StoreError::invalid_params("expected BYTE_ARRAY values column")),
        };
        if raw_vals.len() % 4 != 0 {
            return Err(StoreError::invalid_params("vector byte length is not multiple of 4 (float32 LE)"));
        }
        let values: Vec<f32> = raw_vals.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        if dim as usize != values.len() {
            return Err(StoreError::invalid_params(format!("dim {dim} does not match {} floats in vector", values.len())));
        }
        let source_item_id = Uuid::parse_str(&id_s).map_err(|_| StoreError::invalid_params("invalid source_item_id uuid in parquet"))?;
        out.push(VectorRow { source_item_id, rep_kind, source_item_kind, model_fingerprint, dim, values });
    }
    Ok(out)
}
