//! Measure how two annotations of the same set agree.
//!
//! Cohen's kappa is computed over the same/different decision on every
//! pair of faces both annotators labelled. Relabelling p001 to p002 is
//! the same clustering and must not count as a disagreement; splitting a
//! pair that the other annotator keeps together must lower the kappa.

use super::{parse_labels, write_json};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct AgreeOptions {
    pub a: PathBuf,
    pub b: PathBuf,
    pub out: Option<PathBuf>,
}

fn reviewed_map(text: &str) -> Result<BTreeMap<usize, i64>, String> {
    let mut map = BTreeMap::new();
    for row in parse_labels(text)? {
        if row.status == "ok" && row.person_id >= 0 {
            map.insert(row.face_index, row.person_id);
        }
    }
    Ok(map)
}

pub fn agree(left_text: &str, right_text: &str) -> Result<Value, String> {
    let left = reviewed_map(left_text)?;
    let right = reviewed_map(right_text)?;
    let common: Vec<usize> = left
        .keys()
        .filter(|index| right.contains_key(*index))
        .copied()
        .collect();
    let compared = common.len();
    let mut exact = 0usize;
    let mut true_same = 0usize;
    let mut false_same = 0usize;
    let mut true_different = 0usize;
    let mut false_different = 0usize;
    for (position, face) in common.iter().enumerate() {
        if left[face] == right[face] {
            exact += 1;
        }
        for other in common.iter().skip(position + 1) {
            let left_same = left[face] == left[other];
            let right_same = right[face] == right[other];
            match (left_same, right_same) {
                (true, true) => true_same += 1,
                (true, false) => false_same += 1,
                (false, true) => false_different += 1,
                (false, false) => true_different += 1,
            }
        }
    }
    let pairs = true_same + false_same + true_different + false_different;
    let (agreement, kappa) = if pairs == 0 {
        (1.0, 1.0)
    } else {
        let pairs_f = pairs as f64;
        let agreement = (true_same + true_different) as f64 / pairs_f;
        let p_same = (true_same + false_same) as f64 / pairs_f;
        let p_different = (true_different + false_different) as f64 / pairs_f;
        let expected = p_same * p_same + p_different * p_different;
        let kappa = if (1.0 - expected).abs() < f64::EPSILON {
            1.0
        } else {
            (agreement - expected) / (1.0 - expected)
        };
        (agreement, kappa)
    };
    let face_agreement = if compared == 0 {
        1.0
    } else {
        exact as f64 / compared as f64
    };
    Ok(json!({
        "faces_compared": compared,
        "pairs_compared": pairs,
        "true_same": true_same,
        "false_same": false_same,
        "true_different": true_different,
        "false_different": false_different,
        "face_agreement": (face_agreement * 10000.0).round() / 10000.0,
        "agreement": (agreement * 10000.0).round() / 10000.0,
        "kappa": (kappa * 10000.0).round() / 10000.0,
    }))
}

pub fn run(options: &AgreeOptions) -> Result<Value, String> {
    let left_text = std::fs::read_to_string(&options.a)
        .map_err(|e| format!("read {}: {e}", options.a.display()))?;
    let right_text = std::fs::read_to_string(&options.b)
        .map_err(|e| format!("read {}: {e}", options.b.display()))?;
    let report = agree(&left_text, &right_text)?;
    if let Some(out) = &options.out {
        write_json(out, &report)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::t_face::eval_set::LABELS_HEADER;

    fn labels(rows: &[(usize, i64)]) -> String {
        let mut text = format!("{LABELS_HEADER}\n");
        for (index, person) in rows {
            text.push_str(&format!("{index}\t{person}\tok\treviewed\n"));
        }
        text
    }

    #[test]
    fn identical_annotations_have_kappa_one() {
        let rows = [(0, 1), (1, 1), (2, 2), (3, 2)];
        let report = agree(&labels(&rows), &labels(&rows)).unwrap();
        assert_eq!(report["faces_compared"], 4);
        assert_eq!(report["agreement"], 1.0);
        assert_eq!(report["kappa"], 1.0);
    }

    #[test]
    fn relabelling_identities_is_the_same_clustering() {
        let left = labels(&[(0, 1), (1, 1), (2, 2), (3, 2)]);
        // Swap the two identity numbers: no pair changed its same/different decision.
        let right = labels(&[(0, 2), (1, 2), (2, 1), (3, 1)]);
        let report = agree(&left, &right).unwrap();
        assert_eq!(report["face_agreement"], 0.0, "face-level labels all differ");
        assert_eq!(report["kappa"], 1.0, "the pairwise clustering is identical");
    }

    #[test]
    fn splitting_a_pair_lowers_kappa() {
        let left = labels(&[(0, 1), (1, 1), (2, 2), (3, 2)]);
        let right = labels(&[(0, 1), (1, 3), (2, 2), (3, 2)]);
        let report = agree(&left, &right).unwrap();
        assert!(
            report["kappa"].as_f64().unwrap() < 1.0,
            "splitting a pair must be a disagreement"
        );
    }
}
