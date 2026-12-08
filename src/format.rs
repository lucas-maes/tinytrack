use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunMeta {
    pub project: String,
    pub id: String,
    pub config: Value,
    pub tags: Vec<String>,
    pub created_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum LifecycleState {
    Started = 0,
    Preempted = 1,
    Finished = 2,
    Crashed = 3,
}

impl LifecycleState {
    pub fn from_u8(v: u8) -> io::Result<Self> {
        match v {
            0 => Ok(Self::Started),
            1 => Ok(Self::Preempted),
            2 => Ok(Self::Finished),
            3 => Ok(Self::Crashed),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "bad lifecycle state")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuSample {
    pub idx: u8,
    pub util: u8,
    pub mem_used_mb: u32,
    pub mem_total_mb: u32,
    pub temp_c: u8,
    pub power_w: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    DefineMetric { id: u32, name: String },
    ScalarBatch { step: u64, wall_ms: u64, values: Vec<(u32, f64)> },
    MediaRef { step: u64, wall_ms: u64, metric_id: u32, mime: String, rel_path: String },
    SystemSample { wall_ms: u64, cpu_pct: f32, ram_mb: u32, gpus: Vec<GpuSample> },
    Lifecycle { wall_ms: u64, state: LifecycleState },
}

const TAG_DEFINE_METRIC: u8 = 0x01;
const TAG_SCALAR_BATCH: u8 = 0x02;
const TAG_MEDIA_REF: u8 = 0x03;
const TAG_SYSTEM_SAMPLE: u8 = 0x04;
const TAG_LIFECYCLE: u8 = 0x05;

impl Record {
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(64);
        match self {
            Record::DefineMetric { id, name } => {
                buf.push(TAG_DEFINE_METRIC);
                buf.extend_from_slice(&id.to_le_bytes());
                write_str(&mut buf, name);
            }
            Record::ScalarBatch { step, wall_ms, values } => {
                buf.push(TAG_SCALAR_BATCH);
                buf.extend_from_slice(&step.to_le_bytes());
                buf.extend_from_slice(&wall_ms.to_le_bytes());
                buf.extend_from_slice(&(values.len() as u16).to_le_bytes());
                for &(mid, val) in values {
                    buf.extend_from_slice(&mid.to_le_bytes());
                    buf.extend_from_slice(&val.to_le_bytes());
                }
            }
            Record::MediaRef { step, wall_ms, metric_id, mime, rel_path } => {
                buf.push(TAG_MEDIA_REF);
                buf.extend_from_slice(&step.to_le_bytes());
                buf.extend_from_slice(&wall_ms.to_le_bytes());
                buf.extend_from_slice(&metric_id.to_le_bytes());
                write_str(&mut buf, mime);
                write_str(&mut buf, rel_path);
            }
            Record::SystemSample { wall_ms, cpu_pct, ram_mb, gpus } => {
                buf.push(TAG_SYSTEM_SAMPLE);
                buf.extend_from_slice(&wall_ms.to_le_bytes());
                buf.extend_from_slice(&cpu_pct.to_le_bytes());
                buf.extend_from_slice(&ram_mb.to_le_bytes());
                buf.push(gpus.len().min(255) as u8);
                for g in gpus.iter().take(255) {
                    buf.push(g.idx);
                    buf.push(g.util);
                    buf.extend_from_slice(&g.mem_used_mb.to_le_bytes());
                    buf.extend_from_slice(&g.mem_total_mb.to_le_bytes());
                    buf.push(g.temp_c);
                    buf.extend_from_slice(&g.power_w.to_le_bytes());
                }
            }
            Record::Lifecycle { wall_ms, state } => {
                buf.push(TAG_LIFECYCLE);
                buf.extend_from_slice(&wall_ms.to_le_bytes());
                buf.push(*state as u8);
            }
        }
        buf
    }

    pub fn decode(data: &[u8]) -> io::Result<Self> {
        let mut cur = Cursor(data, 0);
        let tag = cur.u8()?;
        match tag {
            TAG_DEFINE_METRIC => Ok(Record::DefineMetric {
                id: cur.u32()?,
                name: cur.str()?,
            }),
            TAG_SCALAR_BATCH => {
                let step = cur.u64()?;
                let wall_ms = cur.u64()?;
                let count = cur.u16()? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push((cur.u32()?, cur.f64()?));
                }
                Ok(Record::ScalarBatch { step, wall_ms, values })
            }
            TAG_MEDIA_REF => Ok(Record::MediaRef {
                step: cur.u64()?,
                wall_ms: cur.u64()?,
                metric_id: cur.u32()?,
                mime: cur.str()?,
                rel_path: cur.str()?,
            }),
            TAG_SYSTEM_SAMPLE => {
                let wall_ms = cur.u64()?;
                let cpu_pct = cur.f32()?;
                let ram_mb = cur.u32()?;
                let n = cur.u8()? as usize;
                let mut gpus = Vec::with_capacity(n);
                for _ in 0..n {
                    gpus.push(GpuSample {
                        idx: cur.u8()?,
                        util: cur.u8()?,
                        mem_used_mb: cur.u32()?,
                        mem_total_mb: cur.u32()?,
                        temp_c: cur.u8()?,
                        power_w: cur.u16()?,
                    });
                }
                Ok(Record::SystemSample { wall_ms, cpu_pct, ram_mb, gpus })
            }
            TAG_LIFECYCLE => Ok(Record::Lifecycle {
                wall_ms: cur.u64()?,
                state: LifecycleState::from_u8(cur.u8()?)?,
            }),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unknown record tag")),
        }
    }
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    let len = b.len().min(u16::MAX as usize);
    buf.extend_from_slice(&(len as u16).to_le_bytes());
    buf.extend_from_slice(&b[..len]);
}

struct Cursor<'a>(&'a [u8], usize);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.1 + n > self.0.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated record"));
        }
        let s = &self.0[self.1..self.1 + n];
        self.1 += n;
        Ok(s)
    }
    fn u8(&mut self) -> io::Result<u8> { Ok(self.take(1)?[0]) }
    fn u16(&mut self) -> io::Result<u16> { Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap())) }
    fn u32(&mut self) -> io::Result<u32> { Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap())) }
    fn u64(&mut self) -> io::Result<u64> { Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap())) }
    fn f32(&mut self) -> io::Result<f32> { Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap())) }
    fn f64(&mut self) -> io::Result<f64> { Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap())) }
    fn str(&mut self) -> io::Result<String> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf8"))
    }
}
