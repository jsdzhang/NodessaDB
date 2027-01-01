//! Schema-driven compact row encoding: null bitmap, then fixed-width fields,
//! then length-prefixed variable-width fields.
//!
//! The encoding is deliberately not self-describing: every row is read and
//! written together with its table's column schema. That keeps rows compact
//! and lets decoding validate column types without parsing per-value tags.

use nodessa_types::{DataType, Value};

use crate::error::StorageError;

/// One column of a node or relationship table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSchema {
    pub name: String,
    pub data_type: DataType,
}

impl ColumnSchema {
    /// Creates a column definition.
    pub fn new(name: impl Into<String>, data_type: DataType) -> Self {
        Self {
            name: name.into(),
            data_type,
        }
    }

    /// Returns whether this column type is supported by the stage 2 row codec.
    pub fn is_supported_type(&self) -> bool {
        matches!(
            self.data_type,
            DataType::Bool | DataType::Int64 | DataType::Float64 | DataType::String
        )
    }
}

fn bitmap_len(column_count: usize) -> usize {
    column_count.div_ceil(8)
}

fn validate_schema(columns: &[ColumnSchema]) -> Result<(), StorageError> {
    for column in columns {
        if !column.is_supported_type() {
            return Err(StorageError::RowEncoding(format!(
                "column `{}` has unsupported type {}",
                column.name, column.data_type
            )));
        }
    }
    Ok(())
}

fn encode_varint(mut value: usize, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7F) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn decode_varint(bytes: &[u8], offset: &mut usize) -> Result<usize, StorageError> {
    let mut result = 0usize;
    let mut shift = 0u32;
    loop {
        let byte = *bytes
            .get(*offset)
            .ok_or_else(|| StorageError::RowEncoding("truncated varint".into()))?;
        *offset += 1;
        let part = (byte & 0x7F) as usize;
        if shift >= usize::BITS && part != 0 {
            return Err(StorageError::RowEncoding("varint overflow".into()));
        }
        result |= part
            .checked_shl(shift)
            .ok_or_else(|| StorageError::RowEncoding("varint overflow".into()))?;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift > usize::BITS + 7 {
            return Err(StorageError::RowEncoding("varint overflow".into()));
        }
    }
}

fn check_value_type(column: &ColumnSchema, value: &Value) -> Result<(), StorageError> {
    if value.is_null() {
        return Ok(());
    }
    let matches = match column.data_type {
        DataType::Bool => matches!(value, Value::Bool(_)),
        DataType::Int64 => matches!(value, Value::Int64(_)),
        DataType::Float64 => matches!(value, Value::Float64(_)),
        DataType::String => matches!(value, Value::String(_)),
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(StorageError::RowEncoding(format!(
            "column `{}` expects {}, got {}",
            column.name,
            column.data_type,
            value.data_type()
        )))
    }
}

/// Encodes one row according to `columns`.
///
/// Layout:
/// 1. `ceil(ncols / 8)` bytes of null bitmap (bit `i` set = column `i` is NULL)
/// 2. non-null fixed-width columns in schema order (BOOL 1 byte, INT64/FLOAT64 8 bytes LE)
/// 3. non-null STRING columns in schema order as varint byte length + UTF-8 bytes
pub fn encode_row(columns: &[ColumnSchema], values: &[Value]) -> Result<Vec<u8>, StorageError> {
    validate_schema(columns)?;
    if columns.len() != values.len() {
        return Err(StorageError::RowEncoding(format!(
            "expected {} values, got {}",
            columns.len(),
            values.len()
        )));
    }
    for (column, value) in columns.iter().zip(values) {
        check_value_type(column, value)?;
    }

    let mut out = vec![0u8; bitmap_len(columns.len())];
    for (index, (_, value)) in columns.iter().zip(values).enumerate() {
        if value.is_null() {
            out[index / 8] |= 1 << (index % 8);
        }
    }

    // Fixed-width fields.
    for (column, value) in columns.iter().zip(values) {
        if value.is_null() {
            continue;
        }
        match (&column.data_type, value) {
            (DataType::Bool, Value::Bool(v)) => out.push(u8::from(*v)),
            (DataType::Int64, Value::Int64(v)) => out.extend_from_slice(&v.to_le_bytes()),
            (DataType::Float64, Value::Float64(v)) => out.extend_from_slice(&v.to_le_bytes()),
            _ => {}
        }
    }

    // Variable-width fields.
    for (column, value) in columns.iter().zip(values) {
        if value.is_null() {
            continue;
        }
        if let (DataType::String, Value::String(text)) = (&column.data_type, value) {
            encode_varint(text.len(), &mut out);
            out.extend_from_slice(text.as_bytes());
        }
    }
    Ok(out)
}

/// Decodes one row encoded by [`encode_row`].
pub fn decode_row(columns: &[ColumnSchema], bytes: &[u8]) -> Result<Vec<Value>, StorageError> {
    validate_schema(columns)?;
    let bitmap_bytes = bitmap_len(columns.len());
    if bytes.len() < bitmap_bytes {
        return Err(StorageError::RowEncoding(
            "row is shorter than the null bitmap".into(),
        ));
    }
    let bitmap = &bytes[..bitmap_bytes];
    let is_null = |index: usize| -> bool { bitmap[index / 8] & (1 << (index % 8)) != 0 };
    let mut offset = bitmap_bytes;
    let mut values: Vec<Value> = vec![Value::Null; columns.len()];

    // Fixed-width fields.
    for (index, column) in columns.iter().enumerate() {
        if is_null(index) {
            continue;
        }
        match column.data_type {
            DataType::Bool => {
                let byte = *bytes
                    .get(offset)
                    .ok_or_else(|| StorageError::RowEncoding("truncated BOOL column".into()))?;
                offset += 1;
                values[index] = Value::Bool(match byte {
                    0 => false,
                    1 => true,
                    _ => {
                        return Err(StorageError::RowEncoding(format!(
                            "invalid BOOL byte {byte}"
                        )));
                    }
                });
            }
            DataType::Int64 => {
                let end = offset
                    .checked_add(8)
                    .ok_or_else(|| StorageError::RowEncoding("INT64 offset overflow".into()))?;
                let slice = bytes
                    .get(offset..end)
                    .ok_or_else(|| StorageError::RowEncoding("truncated INT64 column".into()))?;
                offset = end;
                values[index] = Value::Int64(i64::from_le_bytes(slice.try_into().unwrap()));
            }
            DataType::Float64 => {
                let end = offset
                    .checked_add(8)
                    .ok_or_else(|| StorageError::RowEncoding("FLOAT64 offset overflow".into()))?;
                let slice = bytes
                    .get(offset..end)
                    .ok_or_else(|| StorageError::RowEncoding("truncated FLOAT64 column".into()))?;
                offset = end;
                values[index] = Value::Float64(f64::from_le_bytes(slice.try_into().unwrap()));
            }
            DataType::String => {}
            _ => unreachable!("schema validated above"),
        }
    }

    // Variable-width fields.
    for (index, column) in columns.iter().enumerate() {
        if is_null(index) {
            continue;
        }
        if column.data_type == DataType::String {
            let len = decode_varint(bytes, &mut offset)?;
            let end = offset
                .checked_add(len)
                .ok_or_else(|| StorageError::RowEncoding("STRING length overflow".into()))?;
            let slice = bytes
                .get(offset..end)
                .ok_or_else(|| StorageError::RowEncoding("truncated STRING column".into()))?;
            let text = std::str::from_utf8(slice)
                .map_err(|_| StorageError::RowEncoding("invalid UTF-8 in STRING column".into()))?;
            values[index] = Value::String(text.to_owned());
            offset = end;
        }
    }

    if offset != bytes.len() {
        return Err(StorageError::RowEncoding(format!(
            "trailing {} bytes after row payload",
            bytes.len() - offset
        )));
    }
    Ok(values)
}

/// Type-tagged encoding used for primary-key uniqueness maps.
///
/// `Null` is rejected because primary-key columns cannot be null.
pub fn encode_key(value: &Value) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::new();
    match value {
        Value::Null => {
            return Err(StorageError::RowEncoding(
                "NULL cannot be used as a primary key".into(),
            ));
        }
        Value::Bool(v) => {
            out.push(1);
            out.push(u8::from(*v));
        }
        Value::Int64(v) => {
            out.push(2);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::Float64(v) => {
            out.push(3);
            let normalized = if *v == 0.0 { 0.0 } else { *v };
            out.extend_from_slice(&normalized.to_bits().to_le_bytes());
        }
        Value::String(v) => {
            out.push(4);
            encode_varint(v.len(), &mut out);
            out.extend_from_slice(v.as_bytes());
        }
        other => {
            return Err(StorageError::RowEncoding(format!(
                "unsupported primary key type {}",
                other.data_type()
            )));
        }
    }
    Ok(out)
}

/// Returns a display string for a primary-key value in error messages.
pub fn key_display(value: &Value) -> String {
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(Debug, Clone)]
    struct RowCase {
        columns: Vec<ColumnSchema>,
        values: Vec<Value>,
    }

    fn column_strategy() -> impl Strategy<Value = ColumnSchema> {
        let ty = prop_oneof![
            Just(DataType::Bool),
            Just(DataType::Int64),
            Just(DataType::Float64),
            Just(DataType::String),
        ];
        (0..8usize, ty).prop_map(|(index, data_type)| ColumnSchema {
            name: format!("c{index}"),
            data_type,
        })
    }

    fn row_case_strategy() -> impl Strategy<Value = RowCase> {
        prop::collection::vec(column_strategy(), 0..8).prop_flat_map(|columns| {
            let raw = prop::collection::vec(
                (any::<bool>(), any::<i64>(), any::<f64>(), "\\PC{0,12}"),
                columns.len(),
            );
            raw.prop_map(move |raws| {
                let values = columns
                    .iter()
                    .zip(raws)
                    .map(|(column, (is_null, int_value, float_value, text))| {
                        if is_null {
                            Value::Null
                        } else {
                            match column.data_type {
                                DataType::Bool => Value::Bool(int_value >= 0),
                                DataType::Int64 => Value::Int64(int_value),
                                DataType::Float64 => Value::Float64(if float_value.is_nan() {
                                    0.0
                                } else {
                                    float_value
                                }),
                                DataType::String => Value::String(text),
                                _ => unreachable!("column_strategy only creates scalar columns"),
                            }
                        }
                    })
                    .collect();
                RowCase {
                    columns: columns.clone(),
                    values,
                }
            })
        })
    }

    proptest! {
        #[test]
        fn row_encode_decode_roundtrip(case in row_case_strategy()) {
            let bytes = encode_row(&case.columns, &case.values).unwrap();
            let decoded = decode_row(&case.columns, &bytes).unwrap();
            prop_assert_eq!(decoded, case.values);
        }
    }

    #[test]
    fn checks_type_mismatch_and_truncation() {
        let columns = vec![
            ColumnSchema::new("name", DataType::String),
            ColumnSchema::new("age", DataType::Int64),
        ];
        assert!(encode_row(&columns, &[Value::Int64(1), Value::Int64(2)]).is_err());
        let bytes =
            encode_row(&columns, &[Value::String("Alice".into()), Value::Int64(30)]).unwrap();
        assert!(decode_row(&columns, &bytes[..bytes.len() - 1]).is_err());
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(decode_row(&columns, &trailing).is_err());
    }

    #[test]
    fn empty_row_is_empty_bytes() {
        let bytes = encode_row(&[], &[]).unwrap();
        assert!(bytes.is_empty());
        assert_eq!(decode_row(&[], &bytes).unwrap(), Vec::<Value>::new());
    }

    #[test]
    fn primary_keys_are_type_tagged() {
        assert_ne!(
            encode_key(&Value::Int64(1)).unwrap(),
            encode_key(&Value::String("1".into())).unwrap()
        );
        assert!(encode_key(&Value::Null).is_err());
    }
}
