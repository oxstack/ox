//! The operator's own order for their hosts.
//!
//! A device saves a list of host identifiers. Every list of hosts on that
//! device (Home's All hosts overview, the Hosts screen, the host picker and
//! Settings) passes through [`apply`], so they agree. A host the saved list
//! does not name, such as one paired since, follows the named hosts in the
//! order the caller gave, which is the order used before any was chosen.

/// `items` in the saved order. Items whose identifier is not in `saved` keep
/// the caller's order and follow the ones that are. An identifier in `saved`
/// that matches no item is ignored, so a removed host leaves no gap.
pub fn apply<T>(mut items: Vec<T>, saved: &[String], id: impl Fn(&T) -> &str) -> Vec<T> {
    // A stable sort keeps the caller's order among the unnamed items.
    items.sort_by_key(|item| {
        saved
            .iter()
            .position(|known| known == id(item))
            .unwrap_or(usize::MAX)
    });
    items
}

/// The list to save after moving `id` one place up or down among `shown`, the
/// identifiers as the screen lists them now. The result names every shown
/// host, so a host that was unnamed stays where the operator saw it. A move
/// past either end, or of an identifier that is not shown, changes nothing.
pub fn moved(shown: &[String], id: &str, up: bool) -> Vec<String> {
    let mut order = shown.to_vec();
    let Some(from) = order.iter().position(|known| known == id) else {
        return order;
    };
    let to = if up {
        from.checked_sub(1)
    } else {
        Some(from + 1).filter(|to| *to < order.len())
    };
    if let Some(to) = to {
        order.swap(from, to);
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn applied(items: &[&str], saved: &[&str]) -> Vec<String> {
        apply(names(items), &names(saved), |item| item.as_str())
    }

    #[test]
    fn saved_hosts_come_first_in_their_saved_order() {
        assert_eq!(
            applied(&["alpha", "beta", "gamma"], &["gamma", "alpha"]),
            names(&["gamma", "alpha", "beta"])
        );
    }

    #[test]
    fn without_a_saved_order_the_callers_order_stands() {
        assert_eq!(applied(&["beta", "alpha"], &[]), names(&["beta", "alpha"]));
    }

    #[test]
    fn unnamed_hosts_keep_the_callers_order_after_the_named_ones() {
        assert_eq!(
            applied(&["delta", "alpha", "charlie", "beta"], &["beta"]),
            names(&["beta", "delta", "alpha", "charlie"])
        );
    }

    #[test]
    fn a_saved_host_that_is_gone_leaves_no_gap() {
        assert_eq!(
            applied(&["alpha", "beta"], &["removed", "beta", "alpha"]),
            names(&["beta", "alpha"])
        );
    }

    #[test]
    fn hosts_that_share_an_identifier_stay_together_in_the_callers_order() {
        let items = vec![("same", 1), ("other", 2), ("same", 3)];
        let ordered = apply(items, &names(&["same"]), |item| item.0);
        assert_eq!(ordered, vec![("same", 1), ("same", 3), ("other", 2)]);
    }

    #[test]
    fn moving_swaps_with_the_neighbour() {
        let shown = names(&["alpha", "beta", "gamma"]);
        assert_eq!(
            moved(&shown, "beta", true),
            names(&["beta", "alpha", "gamma"])
        );
        assert_eq!(
            moved(&shown, "beta", false),
            names(&["alpha", "gamma", "beta"])
        );
    }

    #[test]
    fn moving_past_an_end_or_an_unknown_host_changes_nothing() {
        let shown = names(&["alpha", "beta"]);
        assert_eq!(moved(&shown, "alpha", true), shown);
        assert_eq!(moved(&shown, "beta", false), shown);
        assert_eq!(moved(&shown, "missing", true), shown);
        assert_eq!(moved(&[], "alpha", false), Vec::<String>::new());
    }

    #[test]
    fn a_move_names_every_shown_host_so_an_unnamed_one_stays_put() {
        // Only "beta" was saved; the screen shows beta, alpha, gamma.
        let shown = applied(&["alpha", "beta", "gamma"], &["beta"]);
        let saved = moved(&shown, "gamma", true);
        assert_eq!(saved, names(&["beta", "gamma", "alpha"]));
        let again = apply(names(&["alpha", "beta", "gamma"]), &saved, |item| {
            item.as_str()
        });
        assert_eq!(again, saved);
    }
}
