//! Stands in for ffprobe and ffmpeg while `pgo.py` trains, so that the audio code is measured without
//! installing FFmpeg. Not part of any release.

use std::io::Write;

fn main() {
    let is_probe = std::env::args().any(|arg| arg == "-show_entries");
    let pcm = std::env::var_os("PGO_TRAINING_PCM").expect("PGO_TRAINING_PCM is not set");
    let mut stdout = std::io::stdout().lock();
    if is_probe {
        let samples = std::fs::metadata(pcm).expect("cannot read the PCM file").len() / 2;
        write!(
            stdout,
            r#"{{"streams":[{{"index":0,"codec_type":"audio","codec_name":"pcm_s16le","channels":1}}],"format":{{"duration":"{}"}}}}"#,
            samples as f64 / 8000.0
        )
        .expect("cannot write the probe result");
    } else {
        let data = std::fs::read(pcm).expect("cannot read the PCM file");
        stdout.write_all(&data).expect("cannot write the audio");
    }
}
