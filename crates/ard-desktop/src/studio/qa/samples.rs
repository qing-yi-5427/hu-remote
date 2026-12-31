//! Avoid retaining a JSON object tree for every second of a long QA session.
//! The external reader should see the complete document or no document.
use serde_json::Value;
use std::{
    io::{self, BufWriter, Write},
    path::Path,
};
use tempfile::NamedTempFile;

pub(super) struct Samples {
    output: BufWriter<NamedTempFile>,
    first: bool,
}

impl Samples {
    pub(super) fn start(dir: &Path) -> io::Result<Self> {
        let mut output = BufWriter::new(NamedTempFile::new_in(dir)?);
        output.write_all(b"{\"samples\":[")?;
        Ok(Self {
            output,
            first: true,
        })
    }

    pub(super) fn push(&mut self, sample: &Value) -> io::Result<()> {
        if !self.first {
            self.output.write_all(b",\n")?;
        }
        self.first = false;
        serde_json::to_writer(&mut self.output, sample)?;
        Ok(())
    }

    pub(super) fn finish(mut self, dir: &Path, meta: Value) -> io::Result<()> {
        let Value::Object(fields) = meta else {
            return Err(io::Error::other("expected QA report fields"));
        };
        self.output.write_all(b"]")?;
        for (key, value) in fields {
            if key == "samples" {
                return Err(io::Error::other("duplicate QA samples"));
            }
            self.output.write_all(b",\n")?;
            serde_json::to_writer(&mut self.output, &key)?;
            self.output.write_all(b":")?;
            serde_json::to_writer(&mut self.output, &value)?;
        }
        self.output.write_all(b"}\n")?;
        let file = self.output.into_inner().map_err(|err| err.into_error())?;
        file.persist_noclobber(dir.join("window.json"))
            .map_err(|err| err.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn streamed_report_keeps_the_window_schema_and_time_order() {
        for n in [0, 1, 2, 12_000] {
            let dir = tempdir().unwrap();
            let path = dir.path().join("window.json");
            let mut stream = Samples::start(dir.path()).unwrap();
            for t in 0..n {
                stream
                    .push(&json!({"t":t,"audio":{"decoded":t*100}}))
                    .unwrap();
            }
            assert!(!path.exists());
            stream
                .finish(
                    dir.path(),
                    json!({"ended":false,"display_answers":["virtual"],"key\"":"event\n"}),
                )
                .unwrap();
            let data: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(data["key\""], "event\n");
            assert_eq!(data["display_answers"], json!(["virtual"]));
            let samples = data["samples"].as_array().unwrap();
            assert_eq!(samples.len(), n);
            for (i, s) in samples.iter().enumerate() {
                assert_eq!(s["t"], i);
                assert_eq!(s["audio"]["decoded"], i * 100);
            }
        }
    }

    #[test]
    fn partial_or_colliding_output_is_not_published() {
        let dir = tempdir().unwrap();
        let stream = Samples::start(dir.path()).unwrap();
        assert!(stream.finish(dir.path(), json!({"samples":[]})).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        let path = dir.path().join("window.json");
        fs::write(&path, b"prior").unwrap();
        let stream = Samples::start(dir.path()).unwrap();
        assert!(stream.finish(dir.path(), json!({})).is_err());
        assert_eq!(fs::read(path).unwrap(), b"prior");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
