pub mod cli;
pub mod crypto;
pub mod format;
pub mod import;
pub mod reader;
pub mod server;
pub mod theme;
pub mod tui;
pub mod writer;

#[cfg(feature = "python")]
mod py {
    use crate::crypto::MasterKey;
    use crate::format::LifecycleState;
    use crate::writer::{RunWriter, WriterConfig};
    use pyo3::exceptions::PyValueError;
    use pyo3::prelude::*;
    use std::path::{Path, PathBuf};

    #[pyclass]
    struct PyWriter {
        inner: RunWriter,
    }

    #[pymethods]
    impl PyWriter {
        #[staticmethod]
        #[pyo3(signature = (
            root_dir,
            project,
            run_id,
            shard,
            config_json,
            tags,
            key_file = None,
            encrypt = None,
            flush_interval_ms = 2000,
            write_meta = true
        ))]
        #[allow(clippy::too_many_arguments)]
        fn open(
            py: Python<'_>,
            root_dir: String,
            project: String,
            run_id: String,
            shard: String,
            config_json: String,
            tags: Vec<String>,
            key_file: Option<String>,
            encrypt: Option<bool>,
            flush_interval_ms: u64,
            write_meta: bool,
        ) -> PyResult<Self> {
            let config: serde_json::Value = serde_json::from_str(&config_json)
                .map_err(|e| PyValueError::new_err(format!("invalid config JSON: {e}")))?;

            let key = match encrypt {
                Some(false) => None,
                _ => {
                    let loaded = MasterKey::from_env_or_file(key_file.as_deref().map(Path::new))?;
                    if encrypt == Some(true) && loaded.is_none() {
                        return Err(PyValueError::new_err(
                            "encrypt=True requested, but no key found in key_file, TINYTRACK_KEY_FILE, or TINYTRACK_KEY",
                        ));
                    }
                    loaded
                }
            };

            let cfg = WriterConfig {
                root_dir: PathBuf::from(root_dir),
                project,
                run_id,
                shard,
                config,
                tags,
                key,
                flush_interval_ms,
                write_meta,
            };

            let inner = py.allow_threads(|| RunWriter::open(cfg))?;
            Ok(Self { inner })
        }

        fn run_dir_name(&self) -> &str {
            self.inner.run_dir_name()
        }

        fn log_scalars(&self, step: u64, values: Vec<(String, f64)>) {
            self.inner.log_scalars(step, values);
        }

        fn log_media(
            &self,
            py: Python<'_>,
            step: u64,
            name: String,
            mime: String,
            data: Vec<u8>,
        ) -> PyResult<()> {
            py.allow_threads(|| self.inner.log_media(step, name, mime, data))?;
            Ok(())
        }

        fn set_summary(&self, py: Python<'_>, summary_json: String) -> PyResult<()> {
            let summary: serde_json::Value = serde_json::from_str(&summary_json)
                .map_err(|e| PyValueError::new_err(format!("invalid summary JSON: {e}")))?;
            py.allow_threads(|| self.inner.set_summary(summary))?;
            Ok(())
        }

        fn flush(&self, py: Python<'_>) {
            py.allow_threads(|| self.inner.flush());
        }

        #[pyo3(signature = (state = "finished"))]
        fn finish(&self, py: Python<'_>, state: &str) -> PyResult<()> {
            let st = match state {
                "started" => LifecycleState::Started,
                "preempted" => LifecycleState::Preempted,
                "finished" => LifecycleState::Finished,
                "crashed" => LifecycleState::Crashed,
                other => {
                    return Err(PyValueError::new_err(format!(
                        "invalid lifecycle state: {other}"
                    )))
                }
            };
            py.allow_threads(|| self.inner.finish(st));
            Ok(())
        }
    }

    #[pyfunction]
    fn run_cli(py: Python<'_>, args: Vec<String>) -> i32 {
        py.allow_threads(|| crate::cli::main_with_args(&args))
    }

    #[pymodule]
    fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
        m.add_class::<PyWriter>()?;
        m.add_function(wrap_pyfunction!(run_cli, m)?)?;
        Ok(())
    }
}
