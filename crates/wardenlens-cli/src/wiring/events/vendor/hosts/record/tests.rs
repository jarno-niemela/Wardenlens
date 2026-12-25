use super::*;

/// The choice of the next source. A line per row in the order of arrival, each source as its
/// priority, its latest attempt, and whether it had a turn without a credential since then.
#[test]
fn the_next_source_follows_from_priority_place_and_empty_hands() {
    type Source = (u32, u64, bool);
    let table: [(u32, &[Source], usize); 17] = [
        // Without priority: the oldest attempt, none is the oldest, then the order of arrival.
        (0, &[(0, 5, false)], 0),
        (0, &[(0, 7, false), (0, 5, false), (0, 6, false)], 1),
        (0, &[(0, 5, false), (0, 0, false)], 1),
        (0, &[(0, 0, false), (0, 0, false)], 0),
        // Priority goes first, whatever is left of it, and among such the oldest attempt.
        (0, &[(0, 0, false), (2, 9, false)], 1),
        (0, &[(0, 0, false), (1, 9, false)], 1),
        (1, &[(0, 0, false), (1, 9, false)], 1),
        (0, &[(2, 9, false), (1, 8, false)], 1),
        // After two in a row the others do, if there are any.
        (2, &[(2, 1, false), (0, 9, false), (0, 8, false)], 2),
        (3, &[(2, 1, false), (0, 9, false)], 1),
        (2, &[(2, 9, false), (2, 8, false)], 1),
        // A source that came without a credential goes behind all others.
        (0, &[(0, 0, true), (0, 9, false)], 1),
        (0, &[(2, 1, true), (0, 9, false)], 1),
        (2, &[(0, 0, true), (2, 9, false)], 1),
        // Of several such, the same order as ever.
        (0, &[(0, 0, true), (2, 9, true)], 1),
        (2, &[(2, 1, true), (0, 9, true)], 1),
        (0, &[(0, 7, true), (0, 5, true)], 1),
    ];
    let limits = Limits {
        quick: 2,
        wait: std::time::Duration::from_mins(15),
        metered: true,
    };
    for (in_a_row, line, next) in table {
        let mut record = Record {
            in_a_row,
            ..Record::default()
        };
        let mut numbers = Vec::new();
        for (n, (priority, last, empty)) in line.iter().copied().enumerate() {
            let camera = CameraId::new(&format!("cam-{n}")).unwrap();
            if empty {
                record.empty_handed.insert(camera.clone());
            }
            record
                .places
                .insert(camera.clone(), Place { last, priority });
            numbers.push(record.arrive(&camera, limits));
        }
        let now = Instant::now();
        for (n, number) in numbers.iter().enumerate() {
            if n != next {
                assert_eq!(record.ask(*number, now), Turn::Later, "{in_a_row} {line:?}");
            }
        }
        assert_eq!(record.ask(numbers[next], now), Turn::Yours, "{line:?}");
    }
}
