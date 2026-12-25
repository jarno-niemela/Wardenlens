use super::*;

/// The choice of the next source, a line per row in the order of arrival.
#[test]
fn the_least_rank_goes_first_and_of_equal_ones_the_first_that_came() {
    let now = Instant::now();
    let at = |secs| Rank::Failed(now + std::time::Duration::from_secs(secs));
    let table: [(&[Rank], Option<u64>); 9] = [
        (&[], None),
        (&[at(5)], Some(0)),
        (&[at(5), Rank::New, Rank::Accepted], Some(2)),
        (&[at(5), Rank::New], Some(1)),
        (&[Rank::New, at(0)], Some(0)),
        (&[Rank::Accepted, Rank::Accepted], Some(0)),
        (&[Rank::New, Rank::New], Some(0)),
        (&[at(7), at(5), at(6)], Some(1)),
        (&[at(5), at(5)], Some(0)),
    ];
    for (line, next) in table {
        assert_eq!(first((0..).zip(line.iter().copied())), next, "{line:?}");
    }
}
