use std::io::ErrorKind;
use std::path::PathBuf;

use futures_util::{StreamExt, TryStreamExt};
use tokio::{fs, fs::File, io::AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::app::proofs::{Chunks, MAX_PROOF_BYTES, ProofError, ProofStore};

#[derive(Clone)]
pub struct DiskProofs {
    dir: PathBuf,
}

impl DiskProofs {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, transfer_id: i64) -> PathBuf {
        self.dir.join(format!("{transfer_id}.pdf"))
    }
}

impl ProofStore for DiskProofs {
    async fn save(&self, transfer_id: i64, chunks: Chunks) -> Result<u64, ProofError> {
        fs::create_dir_all(&self.dir).await?;
        let path = self.path(transfer_id);
        let partial = path.with_extension("part");
        let written = write_file(&partial, chunks).await;
        match written {
            Ok(size) => {
                fs::rename(&partial, &path).await?;
                Ok(size)
            }
            Err(err) => {
                let _ = fs::remove_file(&partial).await;
                Err(err)
            }
        }
    }

    async fn open(&self, transfer_id: i64) -> Result<Option<Chunks>, ProofError> {
        match File::open(self.path(transfer_id)).await {
            Ok(file) => Ok(Some(ReaderStream::new(file).boxed())),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }
}

async fn write_file(path: &PathBuf, mut chunks: Chunks) -> Result<u64, ProofError> {
    let mut file = File::create(path).await?;
    let mut size: u64 = 0;
    while let Some(chunk) = chunks.try_next().await? {
        if size == 0 && !chunk.starts_with(b"%PDF-") {
            return Err(ProofError::NotPdf);
        }
        size += chunk.len() as u64;
        if size > MAX_PROOF_BYTES {
            return Err(ProofError::TooLarge);
        }
        file.write_all(&chunk).await?;
    }
    if size == 0 {
        return Err(ProofError::NotPdf);
    }
    file.flush().await?;
    Ok(size)
}
