//! Order locking and sheet filling. A guest's copies are kept on one sheet when they fit,
//! a sheet never mixes two events, and the empty slots of a partial sheet can be filled.
//! Pure functions on item ids and copy counts, so they are easy to test; the sheets are
//! laid out one by one with the print crate's own packing.

use std::collections::HashMap;

use tseva_print as tp;

/// What one sheet prints: (item id, copies).
pub type SheetPlan = Vec<(u64, u32)>;

/// Everything one guest or client ordered.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// The order: a guest number or a client order id.
    pub key: String,
    /// The event it belongs to ("" = the project's own).
    pub tag: String,
    pub items: Vec<(u64, u32)>,
}

/// Items with the same order and event end up in one group, in order of arrival.
pub fn group_items(items: impl IntoIterator<Item = (String, String, u64, u32)>) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (key, tag, id, qty) in items {
        if qty == 0 {
            continue;
        }
        match groups.iter_mut().find(|g| g.key == key && g.tag == tag) {
            Some(g) => g.items.push((id, qty)),
            None => groups.push(Group { key, tag, items: vec![(id, qty)] }),
        }
    }
    groups
}

struct Open {
    plan: SheetPlan,
    used: u32,
}

fn add(plan: &mut SheetPlan, id: u64, n: u32) {
    match plan.iter_mut().find(|x| x.0 == id) {
        Some(x) => x.1 += n,
        None => plan.push((id, n)),
    }
}

/// Cuts the first `n` copies off a list of items.
fn take(items: &mut Vec<(u64, u32)>, mut n: u32) -> SheetPlan {
    let mut out = Vec::new();
    while n > 0 && !items.is_empty() {
        let k = items[0].1.min(n);
        out.push((items[0].0, k));
        items[0].1 -= k;
        n -= k;
        if items[0].1 == 0 {
            items.remove(0);
        }
    }
    out
}

/// Spreads the groups over sheets of `cap` slots. With `together` an order stays on one
/// sheet when it fits (first sheet with room, so gaps are used); an order bigger than a
/// sheet fills whole sheets and the rest is placed like a small order. Events never share
/// a sheet.
pub fn plan_sheets(groups: &[Group], cap: u32, together: bool) -> Vec<SheetPlan> {
    let cap = cap.max(1);
    let mut tags: Vec<&str> = Vec::new();
    for g in groups {
        if !tags.contains(&g.tag.as_str()) {
            tags.push(&g.tag);
        }
    }
    let mut out = Vec::new();
    for tag in tags {
        let mut open: Vec<Open> = Vec::new();
        let place = |open: &mut Vec<Open>, items: &[(u64, u32)]| {
            let total: u32 = items.iter().map(|i| i.1).sum();
            if total == 0 {
                return;
            }
            let slot = match open.iter().position(|s| cap - s.used >= total) {
                Some(i) => i,
                None => {
                    open.push(Open { plan: Vec::new(), used: 0 });
                    open.len() - 1
                }
            };
            for (id, n) in items {
                add(&mut open[slot].plan, *id, *n);
            }
            open[slot].used += total;
        };
        if together {
            for g in groups.iter().filter(|g| g.tag == tag) {
                let mut items = g.items.clone();
                while items.iter().map(|i| i.1).sum::<u32>() > cap {
                    let whole = take(&mut items, cap);
                    open.push(Open { plan: whole, used: cap });
                }
                place(&mut open, &items);
            }
        } else {
            let mut all: Vec<(u64, u32)> = groups.iter().filter(|g| g.tag == tag).flat_map(|g| g.items.clone()).collect();
            while !all.is_empty() {
                let chunk = take(&mut all, cap);
                let used = chunk.iter().map(|i| i.1).sum();
                open.push(Open { plan: chunk, used });
            }
        }
        out.extend(open.into_iter().map(|s| s.plan));
    }
    out
}

/// Free slots on each sheet.
pub fn free_slots(plans: &[SheetPlan], cap: u32) -> Vec<u32> {
    plans.iter().map(|p| cap.saturating_sub(p.iter().map(|i| i.1).sum())).collect()
}

/// Only the sheets that are completely full, and the rest (still partial).
pub fn split_full(plans: Vec<SheetPlan>, cap: u32) -> (Vec<SheetPlan>, Vec<SheetPlan>) {
    plans.into_iter().partition(|p| p.iter().map(|i| i.1).sum::<u32>() >= cap)
}

/// Keeps only the sheets whose magnets are all printed completely by these sheets: a big
/// order that fills two sheets and a bit more is not printed in pieces.
pub fn complete_sheets(mut plans: Vec<SheetPlan>, qty: &HashMap<u64, u32>) -> Vec<SheetPlan> {
    loop {
        let mut got: HashMap<u64, u32> = HashMap::new();
        for (id, n) in plans.iter().flatten() {
            *got.entry(*id).or_default() += n;
        }
        let before = plans.len();
        plans.retain(|p| p.iter().all(|(id, _)| qty.get(id).is_none_or(|q| got.get(id).copied().unwrap_or(0) >= *q)));
        if plans.len() == before {
            return plans;
        }
    }
}

/// Gives every empty slot a spare copy of someone on the same sheet.
pub fn fill_spares(plan: &mut SheetPlan, free: u32) {
    if plan.is_empty() {
        return;
    }
    let ids: Vec<u64> = plan.iter().map(|i| i.0).collect();
    for k in 0..free as usize {
        let id = ids[k % ids.len()];
        add(plan, id, 1);
    }
}

pub fn fill_with(plan: &mut SheetPlan, id: u64, free: u32) {
    if free > 0 {
        add(plan, id, free);
    }
}

/// The sheets laid out: each plan with the print crate's packing, one sheet per plan.
pub fn layout_from_plans(plans: &[SheetPlan], sizes: &HashMap<u64, tp::SizeMm>, opts: &tp::LayoutOptions) -> tp::Layout {
    let mut layout = tp::Layout::default();
    for p in plans {
        let items: Vec<tp::Item> = p.iter().filter_map(|(id, q)| sizes.get(id).map(|s| tp::Item { id: *id, size: *s, quantity: *q })).collect();
        layout.sheets.extend(tp::auto_layout(&items, opts).sheets);
    }
    layout
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(key: &str, tag: &str, id: u64, n: u32) -> Group {
        Group { key: key.into(), tag: tag.into(), items: vec![(id, n)] }
    }

    fn total(p: &SheetPlan) -> u32 {
        p.iter().map(|i| i.1).sum()
    }

    #[test]
    fn small_orders_share_a_sheet_and_gaps_are_used() {
        let plans = plan_sheets(&[g("1", "", 1, 5), g("2", "", 2, 5), g("3", "", 3, 3)], 8, true);
        assert_eq!(plans.len(), 2);
        // The 3 copies went back to the first sheet instead of splitting guest 2.
        assert_eq!(plans[0], vec![(1, 5), (3, 3)]);
        assert_eq!(plans[1], vec![(2, 5)]);
        assert_eq!(free_slots(&plans, 8), vec![0, 3]);
    }

    #[test]
    fn a_big_order_is_split_only_when_it_has_to_be() {
        let plans = plan_sheets(&[g("1", "", 1, 11), g("2", "", 2, 5)], 8, true);
        assert_eq!(plans.iter().map(total).collect::<Vec<_>>(), vec![8, 8]);
        assert_eq!(plans[1], vec![(1, 3), (2, 5)]);
    }

    #[test]
    fn events_never_share_a_sheet() {
        let plans = plan_sheets(&[g("1", "a", 1, 2), g("2", "b", 2, 2), g("3", "a", 3, 2)], 8, true);
        assert_eq!(plans.len(), 2);
        assert!(plans.iter().all(|p| p.iter().all(|i| i.0 != 2) || p.iter().all(|i| i.0 == 2)));
    }

    #[test]
    fn without_locking_copies_fill_sheets_in_order() {
        let plans = plan_sheets(&[g("1", "", 1, 5), g("2", "", 2, 5)], 8, false);
        assert_eq!(plans, vec![vec![(1, 5), (2, 3)], vec![(2, 2)]]);
    }

    #[test]
    fn items_of_one_order_are_grouped_and_empty_ones_dropped() {
        let v = group_items([("7".to_string(), String::new(), 1, 1), ("8".to_string(), String::new(), 2, 2), ("7".to_string(), String::new(), 3, 2), ("9".to_string(), String::new(), 4, 0)]);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].items, vec![(1, 1), (3, 2)]);
    }

    #[test]
    fn a_split_order_waits_for_its_last_sheet() {
        let qty: HashMap<u64, u32> = [(1, 11), (2, 8)].into_iter().collect();
        let plans = vec![vec![(1, 8)], vec![(2, 8)]];
        let full = complete_sheets(plans, &qty);
        assert_eq!(full, vec![vec![(2, 8)]]);
    }

    #[test]
    fn filling_uses_every_free_slot() {
        let mut p = vec![(1, 2), (2, 1)];
        fill_spares(&mut p, 4);
        assert_eq!(total(&p), 7);
        let mut q = vec![(1, 3)];
        fill_with(&mut q, 99, 5);
        assert_eq!(q, vec![(1, 3), (99, 5)]);
        let (full, part) = split_full(vec![vec![(1, 8)], vec![(2, 3)]], 8);
        assert_eq!((full.len(), part.len()), (1, 1));
    }
}
