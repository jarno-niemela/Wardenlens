// ADR 0017 appendix A: OpenH264 inside a process. Scratch crate: [dependencies] openh264 = "=0.9.10". Usage: openh264 FILE.h264
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
fn main() {
    let data = std::fs::read(std::env::args().nth(1).unwrap()).unwrap();
    let (mut d, mut ok, mut none, mut bad, mut size) = (Decoder::new().unwrap(), 0, 0, 0, (0, 0));
    for nal in openh264::nal_units(&data) {
        match d.decode(nal) {
            Ok(Some(p)) => {
                ok += 1;
                size = p.dimensions();
            }
            Ok(None) => none += 1,
            Err(_) => bad += 1,
        }
    }
    println!("pictures {ok} of {size:?}, units without picture {none}, errors {bad}");
}
