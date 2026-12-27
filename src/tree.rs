//! 親子関係のある行を、枝を表す罫線つきの並びに変える。

use std::collections::HashMap;

/// `nodes`は（PID, 親のPID）。兄弟は渡された順に並べ、元の位置と行頭の罫線を返す。
/// 親が含まれない行は根として扱う。
pub fn arrange(nodes: &[(u32, u32)]) -> Vec<(usize, String)> {
    let pids: HashMap<u32, usize> = nodes.iter().enumerate().map(|(i, n)| (n.0, i)).collect();
    let mut roots = Vec::new();
    let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
    for (index, (pid, parent)) in nodes.iter().enumerate() {
        if pid != parent && pids.contains_key(parent) {
            children.entry(*parent).or_default().push(index);
        } else {
            roots.push(index);
        }
    }

    let mut rows = Vec::with_capacity(nodes.len());
    let mut stack: Vec<_> = roots
        .into_iter()
        .rev()
        .map(|index| (index, String::new(), String::new()))
        .collect();
    while let Some((index, prefix, indent)) = stack.pop() {
        rows.push((index, prefix));
        let below = children.remove(&nodes[index].0).unwrap_or_default();
        for (from_last, child) in below.into_iter().rev().enumerate() {
            let (branch, line) = if from_last == 0 {
                ("└ ", "  ")
            } else {
                ("├ ", "│ ")
            };
            stack.push((
                child,
                format!("{indent}{branch}"),
                format!("{indent}{line}"),
            ));
        }
    }
    // PIDの再利用で親子が循環すると、根からたどれない行が残る
    let mut orphans: Vec<_> = children.into_values().flatten().collect();
    orphans.sort_unstable();
    rows.extend(orphans.into_iter().map(|index| (index, String::new())));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_follow_their_parent_with_branches() {
        let nodes = [(5, 2), (1, 0), (2, 1), (3, 1), (4, 2), (9, 7)];
        let rows: Vec<_> = arrange(&nodes)
            .into_iter()
            .map(|(index, prefix)| format!("{prefix}{}", nodes[index].0))
            .collect();
        assert_eq!(rows, ["1", "├ 2", "│ ├ 5", "│ └ 4", "└ 3", "9"]);
    }

    #[test]
    fn every_row_is_kept_when_parents_form_a_cycle() {
        let rows = arrange(&[(1, 2), (2, 1), (3, 3)]);
        assert_eq!(rows.len(), 3);
    }
}
