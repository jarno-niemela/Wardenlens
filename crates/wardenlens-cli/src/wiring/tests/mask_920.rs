//! The routes of the motion mask in the whole service (#920).

use super::*;
use crate::wiring::events::{EventInput, EventInputs};
use wardenlens_ingest::InstantClock;

/// The service gives the routes its port, also when no camera is there to ask for.
#[tokio::test(flavor = "multi_thread")]
async fn the_routes_of_the_mask_have_a_port() {
    let site = Site::new();
    let none = Vec::<EventInput<super::events_315::Scripted>>::new();
    let events = EventInputs::new(InstantClock::new(), none);
    let svc = super::events_315::start_events(&site, Vec::new(), events).await;
    let (status, _) = svc.get("/api/v1/cameras/cam-x/motion-mask").await;
    assert_eq!(status, 404, "503 without a port");
    let (_, result) = svc.shutdown().await;
    result.unwrap();
}
