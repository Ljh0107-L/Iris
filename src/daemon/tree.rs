//! Tree queries over a single snapshot. No host locks or persistent second cache.

use std::collections::{HashMap, HashSet};

use super::info::Info;

pub(super) type Infos = HashMap<String, Info>;

pub(super) fn require<'a>(infos: &'a Infos, id: &str) -> Result<&'a Info, String> {
    infos
        .get(id)
        .ok_or_else(|| format!("there is no session with id `{id}`"))
}

/// Stopping and deleting share the strict descendant permission.
pub(super) fn require_descendant(infos: &Infos, caller: &str, id: &str) -> Result<(), String> {
    require(infos, id)?;
    if !is_descendant(infos, caller, id) {
        return Err(format!(
            "session `{id}` is not a child or descendant of this session"
        ));
    }
    Ok(())
}

/// Follow existing sessions only. Orphans are roots; never revisit a cycle.
fn lineage<'a>(infos: &'a Infos, id: &str) -> impl Iterator<Item = &'a Info> {
    let mut seen = HashSet::new();
    std::iter::successors(infos.get(id), |info| infos.get(info.parent_id.as_deref()?))
        .take_while(move |info| seen.insert(info.id.as_str()))
}

pub(super) fn root_and_depth<'a>(infos: &'a Infos, id: &'a str) -> (&'a str, usize) {
    lineage(infos, id)
        .enumerate()
        .last()
        .map_or((id, 0), |(depth, info)| (&info.id, depth))
}

pub(super) fn is_descendant(infos: &Infos, ancestor: &str, id: &str) -> bool {
    lineage(infos, id).skip(1).any(|info| info.id == ancestor)
}

/// Depth-first traversal. Only the displayed tree needs sibling ordering.
pub(super) fn walk<'a>(
    infos: &'a Infos,
    roots: Vec<&'a str>,
    by_creation: bool,
) -> impl Iterator<Item = (&'a str, usize)> {
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for info in infos.values() {
        if let Some(parent) = info.parent_id.as_deref() {
            children.entry(parent).or_default().push(&info.id);
        }
    }
    if by_creation {
        for ids in children.values_mut() {
            ids.sort_by_key(|id| infos[*id].created);
            ids.reverse();
        }
    }
    let mut stack: Vec<_> = roots.into_iter().rev().map(|id| (id, 0)).collect();
    let mut seen = HashSet::new();
    std::iter::from_fn(move || {
        while let Some((id, depth)) = stack.pop() {
            if seen.insert(id) {
                if let Some(ids) = children.get(id) {
                    stack.extend(ids.iter().map(|&child| (child, depth + 1)));
                }
                return Some((id, depth));
            }
        }
        None
    })
}

pub(super) fn postorder(infos: &Infos, id: &str) -> Vec<String> {
    let mut ids: Vec<_> = walk(infos, vec![id], false)
        .map(|(id, _)| id.to_owned())
        .collect();
    ids.reverse();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(nodes: &[(&str, Option<&str>)]) -> Infos {
        nodes
            .iter()
            .enumerate()
            .map(|(n, &(id, parent))| {
                let info = Info {
                    id: id.into(),
                    parent_id: parent.map(str::to_owned),
                    created: n as u64,
                    ..Info::default()
                };
                (id.into(), info)
            })
            .collect()
    }

    #[test]
    fn display_is_oldest_first_and_removal_is_children_first() {
        let infos = snapshot(&[
            ("r", None),
            ("b", Some("r")),
            ("a", Some("r")),
            ("c", Some("b")),
            ("outside", None),
        ]);
        let listing: Vec<_> = walk(&infos, vec!["r"], true).collect();
        assert_eq!(listing, [("r", 0), ("b", 1), ("c", 2), ("a", 1)]);
        assert_eq!(root_and_depth(&infos, "c"), ("r", 2));
        assert!(is_descendant(&infos, "r", "c"));
        assert!(!is_descendant(&infos, "a", "c"));
        let order = postorder(&infos, "r");
        assert_eq!(order.len(), 4);
        assert_eq!(order[3], "r");
        assert!(order.iter().position(|id| id == "c") < order.iter().position(|id| id == "b"));
    }

    #[test]
    fn cycles_and_missing_parents_terminate() {
        let infos = snapshot(&[("a", Some("b")), ("b", Some("a")), ("c", Some("gone"))]);
        assert_eq!(postorder(&infos, "a"), ["b", "a"]);
        assert_eq!(root_and_depth(&infos, "a"), ("b", 1));
        assert!(!is_descendant(&infos, "c", "a"));
        assert!(require_descendant(&infos, "a", "a").is_err());
        assert!(require_descendant(&infos, "gone", "c").is_err());
        assert_eq!(root_and_depth(&infos, "c"), ("c", 0));
        assert_eq!(postorder(&infos, "gone"), ["c", "gone"]);
        assert_eq!(postorder(&infos, "absent"), ["absent"]);
    }
}
