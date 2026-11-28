//! Runs OCR on a raw frame file (u32 width, u32 height, then BGRA pixels).
//!
//!   cargo run --release --example ocrfile -- <file>

use engine::capture::Frame;
use engine::ocr::{Ocr, Pass};

fn main() {
    let path = std::env::args().nth(1).expect("give a raw frame file");
    let data = std::fs::read(path).expect("read file");
    let w = u32::from_le_bytes(data[0..4].try_into().unwrap());
    let h = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let frame = Frame { w, h, bgra: data[8..].to_vec() };
    let ocr = Ocr::new().unwrap();
    for pass in [Pass::Plain, Pass::Whiteness, Pass::Inverted] {
        let t = std::time::Instant::now();
        let text = ocr.read_pass(&frame, pass).unwrap();
        println!("{pass:?}: {:?} in {:.1} ms", text, t.elapsed().as_secs_f64() * 1000.0);
    }
    let t = std::time::Instant::now();
    let text = ocr.read(&frame).unwrap();
    println!("read(): {:?} in {:.1} ms", text, t.elapsed().as_secs_f64() * 1000.0);
}
