//! Nobody knows any more whether the mask is what the user wants (#920): what was seen up to then filters nothing.

use super::super::areas::FilterSwitch;
use super::super::mask::MotionMask;
use super::super::mask::scenes::QUIET;
use super::Sensitivity::Medium;
use super::stage::*;
use super::*;

impl Stage {
    /// From the next frame on the mask is empty.
    fn forget_mask(&mut self) {
        self.mask = MotionMask::new();
        self.judge.doubt_mask(&mut self.out);
    }

    fn findings(&self) -> Vec<Finding> {
        self.out.iter().map(|j| j.finding).collect()
    }

    fn open_ours(&mut self) {
        let times = at_once(MonoMs::from_millis(self.now));
        let raised_by = analysis(Medium);
        self.judge.open(id(1), times, raised_by, &mut self.out);
    }

    fn lost(&mut self) -> Vec<Judgement> {
        let mut found = Vec::new();
        self.judge.lose_video(&mut found);
        found
    }
}

#[test]
fn an_event_that_is_hidden_is_shown_at_once_and_for_good() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(10));
    assert_eq!(stage.findings(), [Finding::UsualMotion]);
    stage.forget_mask();
    let told = [Finding::UsualMotion, Finding::MaskNotKnown];
    assert_eq!(stage.findings(), told);
    // The mask is known again.
    stage.mask = plant_mask();
    stage.play(&plant(60));
    stage.forget_mask();
    assert_eq!(stage.findings(), told, "said once");
    stage.close(1);
    stage.play(&[QUIET; 3]);
    assert_eq!(stage.lost(), []);
}

/// The look-back of 15 frames belongs to an event.
#[test]
fn an_event_that_opens_within_3_s_is_not_filtered() {
    for (pause, expected) in [
        (0, Finding::MaskNotKnown),
        (14, Finding::MaskNotKnown),
        (15, Finding::UsualMotion),
    ] {
        let mut stage = Stage::ready(plant_mask());
        stage.play(&plant(10));
        stage.forget_mask();
        stage.mask = plant_mask();
        stage.play(&vec![QUIET; pause]);
        stage.open(1);
        stage.play(&plant(10));
        assert_eq!(stage.findings(), [expected], "{pause}");
    }
}

#[test]
fn an_event_that_waits_for_evidence_gets_none_from_before() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(1));
    stage.forget_mask();
    assert_eq!(stage.findings(), [], "there was nothing to take back");
    stage.mask = plant_mask();
    stage.play(&plant(10));
    assert_eq!(stage.findings(), [Finding::MaskNotKnown]);
}

/// Before the loss and after it.
#[test]
fn lost_video_does_not_call_an_open_event_complete() {
    for is_lost_first in [false, true] {
        let mut stage = Stage::ready(plant_mask());
        stage.open_ours();
        stage.play(&plant(20));
        if is_lost_first {
            assert_eq!(stage.lost().len(), 1);
        }
        stage.forget_mask();
        assert_eq!(stage.last(1), Some(Finding::MaskNotKnown));
        assert_eq!(stage.lost(), [], "{is_lost_first}");
    }
}

/// Its judging was over when the mask was still known.
#[test]
fn an_event_that_was_judged_to_its_end_stays_hidden() {
    let mut stage = Stage::ready(plant_mask());
    stage.open_ours();
    stage.play(&plant(20));
    stage.close(1);
    stage.play(&plant(3));
    stage.forget_mask();
    assert_eq!(stage.findings(), [Finding::UsualMotion]);
    assert_eq!(stage.lost().len(), 1);
}

#[test]
fn what_is_real_stays_so_and_the_switch_is_not_the_only_doubt_any_more() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant_and(10, |_| super::super::scene::block(20, 8, 2, 5)));
    stage.forget_mask();
    assert_eq!(stage.verdict(1), REAL);
    let mut stage = Stage::ready(plant_mask());
    stage.set_filter(FilterSwitch::Off);
    stage.open(1);
    stage.play(&plant(10));
    stage.forget_mask();
    let told = [Finding::FilterOff, Finding::MaskNotKnown];
    assert_eq!(stage.findings(), told);
}
