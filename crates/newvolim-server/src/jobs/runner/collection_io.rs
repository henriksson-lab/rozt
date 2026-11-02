//! Typed, range-bounded object-table decoding for collection jobs.

pub(super) fn read_table_f64(
    reader: &ngff_object_table::TableReader,
    column: &str,
    range: std::ops::Range<u64>,
) -> Result<Vec<f64>, String> {
    use ngff_object_table::DType;
    let dtype = reader
        .spec()
        .columns
        .iter()
        .find(|candidate| candidate.name == column)
        .ok_or_else(|| format!("object table lacks column {column:?}"))?
        .dtype;
    macro_rules! convert {
        ($method:ident) => {
            reader
                .$method(column, range)
                .map(|values| values.into_iter().map(|value| value as f64).collect())
                .map_err(|error| error.to_string())
        };
    }
    match dtype {
        DType::U8 => convert!(read_u8),
        DType::U16 => convert!(read_u16),
        DType::U32 => convert!(read_u32),
        DType::U64 => convert!(read_u64),
        DType::I32 => convert!(read_i32),
        DType::I64 => convert!(read_i64),
        DType::F32 => convert!(read_f32),
        DType::F64 => reader
            .read_f64(column, range)
            .map_err(|error| error.to_string()),
    }
}

pub(super) fn read_table_u64(
    reader: &ngff_object_table::TableReader,
    column: &str,
    range: std::ops::Range<u64>,
) -> Result<Vec<u64>, String> {
    use ngff_object_table::DType;
    let dtype = reader
        .spec()
        .columns
        .iter()
        .find(|candidate| candidate.name == column)
        .ok_or_else(|| format!("object table lacks column {column:?}"))?
        .dtype;
    let invalid = || format!("object identity column {column:?} is not an unsigned integer");
    match dtype {
        DType::U8 => reader
            .read_u8(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U16 => reader
            .read_u16(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U32 => reader
            .read_u32(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U64 => reader.read_u64(column, range),
        DType::I32 => reader.read_i32(column, range).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value).map_err(|_| ngff_object_table::Error::Invalid(invalid()))
                })
                .collect()
        }),
        DType::I64 => reader.read_i64(column, range).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value).map_err(|_| ngff_object_table::Error::Invalid(invalid()))
                })
                .collect()
        }),
        DType::F32 | DType::F64 => {
            return Err(invalid());
        }
    }
    .map_err(|error| error.to_string())
}
