use escape_tools::ToolError;

pub(super) enum PartitionPlan {
    None,
    Auto(usize),
    Manual { index: usize, count: usize },
}

pub(super) fn normalize_partition_args(
    partitions: Option<usize>,
    partition_index: Option<usize>,
    partition_count: Option<usize>,
) -> Result<PartitionPlan, ToolError> {
    match (partitions, partition_index, partition_count) {
        (Some(1), None, None | Some(1)) | (None, Some(0), Some(1)) | (None, None, None) => {
            Ok(PartitionPlan::None)
        }
        (Some(p), Some(idx), count) => {
            if let Some(c) = count
                && c != p
            {
                return Err(ToolError::new(format!(
                    "partitions ({p}) does not match partition_count ({c})"
                )));
            }
            if !(2..=16).contains(&p) {
                return Err(ToolError::new("partitions must be between 2 and 16"));
            }
            Ok(PartitionPlan::Manual {
                index: idx,
                count: p,
            })
        }
        (Some(p), None, count) => {
            if let Some(c) = count
                && c != p
            {
                return Err(ToolError::new(format!(
                    "partitions ({p}) does not match partition_count ({c})"
                )));
            }
            if !(2..=16).contains(&p) {
                return Err(ToolError::new("partitions must be between 2 and 16"));
            }
            Ok(PartitionPlan::Auto(p))
        }
        (None, Some(index), Some(count)) => Ok(PartitionPlan::Manual { index, count }),
        (None, Some(_), None) | (None, None, Some(_)) => Err(ToolError::new(
            "partition_index and partition_count must both be provided together",
        )),
    }
}
