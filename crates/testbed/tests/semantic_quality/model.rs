//! A model2vec static embedding model: a SentencePiece Unigram tokenizer, a token-to-vector table
//! (`model.safetensors`, one f32 tensor) and mean pooling, L2-normalised. Written for the
//! measurement only. Normalisation is whitespace folding without Unicode NFKC, so text that NFKC
//! would change (ligatures, full-width forms) may tokenize differently from the reference.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::Path;

use serde::Deserialize;

/// Tokens of a page's lead that make the "lead" vector.
pub const LEAD_TOKENS: usize = 256;
const UNK: u32 = 1;
const PAD: u32 = 0;

#[derive(Deserialize)]
struct TokenizerFile {
    model: UnigramModel,
}

#[derive(Deserialize)]
struct UnigramModel {
    vocab: Vec<(String, f64)>,
}

#[derive(Deserialize)]
struct Tensor {
    shape: [usize; 2],
    data_offsets: [usize; 2],
}

pub struct StaticModel {
    pub dim: usize,
    table: Vec<f32>,
    pieces: HashMap<String, (u32, f64)>,
    max_chars: usize,
    unk_score: f64,
    words: HashMap<String, Vec<u32>>,
}

impl StaticModel {
    pub fn load(dir: &Path) -> Result<StaticModel, String> {
        let tokenizer: TokenizerFile = serde_json::from_slice(
            &std::fs::read(dir.join("tokenizer.json"))
                .map_err(|e| format!("tokenizer.json: {e}"))?,
        )
        .map_err(|e| format!("tokenizer.json: {e}"))?;
        let mut pieces = HashMap::new();
        let mut max_chars = 0;
        let mut min_score = f64::MAX;
        for (id, (piece, score)) in tokenizer.model.vocab.into_iter().enumerate() {
            let id = u32::try_from(id).map_err(|e| e.to_string())?;
            if id == PAD || id == UNK {
                continue;
            }
            max_chars = max_chars.max(piece.chars().count());
            min_score = min_score.min(score);
            pieces.insert(piece, (id, score));
        }

        let mut file = std::fs::File::open(dir.join("model.safetensors"))
            .map_err(|e| format!("model.safetensors: {e}"))?;
        let mut length = [0u8; 8];
        file.read_exact(&mut length).map_err(|e| e.to_string())?;
        let mut header = vec![0u8; u64::from_le_bytes(length) as usize];
        file.read_exact(&mut header).map_err(|e| e.to_string())?;
        let header: HashMap<String, serde_json::Value> =
            serde_json::from_slice(&header).map_err(|e| e.to_string())?;
        let tensor: Tensor = serde_json::from_value(
            header
                .get("embeddings")
                .ok_or("no `embeddings` tensor")?
                .clone(),
        )
        .map_err(|e| e.to_string())?;
        let [rows, dim] = tensor.shape;
        if tensor.data_offsets[1] - tensor.data_offsets[0] != rows * dim * 4 {
            return Err("embeddings: not an f32 tensor".into());
        }
        // Read in chunks into the final Vec, so the 512 MB table is never held twice.
        let mut table = Vec::with_capacity(rows * dim);
        let mut buffer = vec![0u8; 1 << 20];
        let mut left = rows * dim * 4;
        while left > 0 {
            let n = left.min(buffer.len());
            file.read_exact(&mut buffer[..n])
                .map_err(|e| e.to_string())?;
            table.extend(
                buffer[..n]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b)),
            );
            left -= n;
        }
        Ok(StaticModel {
            dim,
            table,
            pieces,
            max_chars,
            unk_score: min_score - 10.0,
            words: HashMap::new(),
        })
    }

    pub fn table_bytes(&self) -> usize {
        self.table.len() * 4
    }

    pub fn clear_cache(&mut self) {
        self.words.clear();
    }

    /// The token ids of `text`, unknown tokens dropped as model2vec does.
    pub fn tokens(&mut self, text: &str) -> Vec<u32> {
        let mut ids = Vec::new();
        for word in text.split(char::is_whitespace).filter(|w| !w.is_empty()) {
            if let Some(cached) = self.words.get(word) {
                ids.extend_from_slice(cached);
                continue;
            }
            let found = self.viterbi(word);
            ids.extend_from_slice(&found);
            self.words.insert(word.to_owned(), found);
        }
        ids
    }

    /// The best segmentation of `▁word` by the sum of piece scores. Pieces never span a space,
    /// so words are segmented alone.
    fn viterbi(&self, word: &str) -> Vec<u32> {
        let key: String = std::iter::once('\u{2581}')
            .chain(word.chars().filter(|c| !c.is_control()))
            .collect();
        let starts: Vec<usize> = key
            .char_indices()
            .map(|(at, _)| at)
            .chain([key.len()])
            .collect();
        let n = starts.len() - 1;
        // best[i]: score, start and id of the last piece of the best path to char i.
        let mut best: Vec<(f64, usize, u32)> = vec![(f64::NEG_INFINITY, 0, UNK); n + 1];
        best[0].0 = 0.0;
        for i in 0..n {
            if best[i].0 == f64::NEG_INFINITY {
                continue;
            }
            let base = best[i].0;
            for end in (i + 1)..=(i + self.max_chars).min(n) {
                if let Some(&(id, score)) = self.pieces.get(&key[starts[i]..starts[end]])
                    && base + score > best[end].0
                {
                    best[end] = (base + score, i, id);
                }
            }
            if base + self.unk_score > best[i + 1].0 {
                best[i + 1] = (base + self.unk_score, i, UNK);
            }
        }
        let mut ids = Vec::new();
        let mut at = n;
        while at > 0 {
            let (_, from, id) = best[at];
            if id != UNK {
                ids.push(id);
            }
            at = from;
        }
        ids.reverse();
        ids
    }

    /// The mean of the tokens' vectors, L2-normalised; zeros for no tokens.
    pub fn pool(&self, ids: &[u32]) -> Vec<f32> {
        let mut sum = vec![0f32; self.dim];
        for &id in ids {
            let row = &self.table[id as usize * self.dim..][..self.dim];
            for (s, r) in sum.iter_mut().zip(row) {
                *s += r;
            }
        }
        let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for s in &mut sum {
                *s /= norm;
            }
        }
        sum
    }
}
