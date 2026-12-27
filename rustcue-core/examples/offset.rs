use rustcue_core::{NoProgressHandler, TimePoint, TimeSpan, align_nosplit, standard_scoring};

fn main() {
    let span = |start, end| TimeSpan::new(TimePoint::from(start), TimePoint::from(end));
    let reference = [span(1000_i64, 2000_i64), span(4000, 5000)];
    let input = [span(3000_i64, 4000_i64), span(6000, 7000)];
    let (offset, _) = align_nosplit(&reference, &input, standard_scoring, NoProgressHandler {});
    assert_eq!(offset.as_i64(), -2000);
    println!("offset: {} ms", offset.as_i64());
}
