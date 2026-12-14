//! candle 版注音選字模型（`zuin-phonetic-v1`）。
//!
//! 這個模型不是標準 transformer encoder：輸入是九個張量
//! `ids, bases, tones, types, positions, mask, proj_pos, target_node,
//! target_ids`，輸出是每個候選列的 log-probability 總和。序列由三塊組成：
//!
//! ```text
//! [BOS] 前文(<=64 字) [SEP] | 共用音節(n-1) | 分支節點 + 候選前綴樹
//! ```
//!
//! 與 ORT 的 forward 逐節點對齊（輸出 `scores` 之前 404 個節點）：
//!
//! - 詞嵌入按 `types` 分派：`type == 1`（音節）用 `base + tone`，其餘用
//!   `char_embedding[ids]`，最後加 `type_embedding`。
//! - 8 層 pre-LN：`x = x + attn(norm1(x))`、`x = x + mlp(norm2(x))`。
//! - RoPE 是 GPT-NeoX 的 rotate-half 形式，只作用在 head 的前後半。
//! - attention 一律是 `[1, heads, seq, seq]`；遮罩用 `-1e9` 加成，與 ORT 的
//!   `-3.4e38` 等價（softmax 後都是 0）。
//! - 只對 `proj_pos` 的列做輸出頭：`dense -> gelu -> norm`，再乘上
//!   `char_embedding` 的全部列，取 `out_ids` 的 27,859 個位置做 log-softmax，
//!   最後依 `target_node`／`target_ids` 取值加總。
//!
//! 推論只讀量化權重（GGUF）：`L` 是 [`ht_infer::candle::LinearOp`]，用
//! [`QuantDense`]；詞嵌入在量化路徑直接交給 [`QMatMul::embedding`]，同一份
//! `QTensor` 同時當輸入查表與輸出投影。
//!
//! 權重由其他 crate 從 ONNX 轉檔產生（`ht-modelgen`：ONNX → fp32
//! safetensors → Q8_0），這裡不負責轉檔，也不會讀 safetensors。

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use candle_core::quantized::{gguf_file, QMatMul};
use candle_core::{Device, Module, Tensor, D};
use candle_nn::ops::{layer_norm, log_softmax, softmax};

use ht_infer::candle::quant::{read_quant, GgufReader, QuantDtype};
use ht_infer::candle::{LinearOp, Lookup};
use ht_infer::{ModelError, Result};

pub use ht_infer::DEFAULT_QUANT_FILE;
/// 隨安裝包散布的 Q8_0 檔名；由 `candle-zh-check --convert --quant q8_0` 產生。
pub const DEFAULT_Q8_0_FILE: &str = "model.q8_0.gguf";
/// 覆寫注音選字權重路徑的環境變數。
pub const WEIGHTS_ENV: &str = "HT_ZH_SELECT_WEIGHTS";
/// LayerNorm 的 epsilon，與 ONNX 圖上的 `epsilon` 相同。
const LAYER_NORM_EPS: f32 = 1e-5;
/// 被遮罩的 attention key 加上這個負值；`exp` 後為 0。
const MASK_PENALTY: f32 = -1e9;
/// attention 分數的縮放，等於 `1 / sqrt(head_dim)`。
const ATTENTION_SCALE: f64 = 0.125;

/// 架構參數；預設值來自 `zh-select/manifest.json` 的 `spec`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZhConfig {
    /// 字元嵌入的列數，含特殊 token。
    pub vocab_size: usize,
    /// 注音 base 數。
    pub base_count: usize,
    /// 聲調數。
    pub tone_count: usize,
    /// 節點種類數。
    pub type_count: usize,
    /// 隱藏層寬度。
    pub hidden: usize,
    /// 層數。
    pub layers: usize,
    /// attention head 數。
    pub heads: usize,
    /// FFN 寬度。
    pub ffn: usize,
    /// 輸出投影實際使用的 token 數（`out_ids` 長度）。
    pub out_len: usize,
}

impl Default for ZhConfig {
    fn default() -> Self {
        Self {
            vocab_size: 27_865,
            base_count: 418,
            tone_count: 6,
            type_count: 3,
            hidden: 512,
            layers: 8,
            heads: 8,
            ffn: 768,
            out_len: 27_859,
        }
    }
}

impl ZhConfig {
    /// 每個 head 的維度。
    pub fn head_dim(&self) -> usize {
        self.hidden / self.heads
    }
}

/// 一次評分的輸入；欄位與 `ht_core::zh::select::Arrays` 同名同序。
#[derive(Debug, Clone, Copy)]
pub struct ZhInput<'a> {
    /// 序列長度。
    pub seq: usize,
    /// 字元 id 序列。
    pub ids: &'a [i64],
    /// 每個位置的注音 base id。
    pub bases: &'a [i64],
    /// 每個位置的聲調 id。
    pub tones: &'a [i64],
    /// 每個位置的節點種類。
    pub types: &'a [i64],
    /// 位置索引。
    pub positions: &'a [i64],
    /// `[seq, seq]` 的注意力遮罩，列優先；`true` 代表可 attend。
    pub mask: &'a [bool],
    /// 要投影的序列索引。
    pub proj_pos: &'a [i64],
    /// 每個候選列在 `proj_pos` 的索引，`[rows, cols]` 展開。
    pub target_node: &'a [i64],
    /// 每個候選列的目標字元位置（`out_ids` 的下標），`[rows, cols]` 展開。
    pub target_ids: &'a [i64],
    /// 候選列數。
    pub rows: usize,
    /// 每個列的候選字數。
    pub cols: usize,
}

/// 權重檔路徑：`HT_ZH_SELECT_WEIGHTS` → `model.q8_0.gguf`（出貨檔）→
/// `model.gguf`（通用名，開發時自行匯出）。出貨檔優先，通用名不能遮蔽
/// 已驗證的 Q8_0；env override 的 hash 由 loader 對根 manifest 驗證。
pub fn weights_path(dir: &Path) -> Option<PathBuf> {
    if let Some(value) = std::env::var_os(WEIGHTS_ENV) {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
    }
    for name in [DEFAULT_Q8_0_FILE, DEFAULT_QUANT_FILE] {
        let path = dir.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// 量化 dense 層；bias 留在 fp32。
struct QuantDense {
    weight: QMatMul,
    bias: Option<Tensor>,
}

impl LinearOp for QuantDense {
    fn apply(&self, x: &Tensor) -> Result<Tensor> {
        let dims = x.dims().to_vec();
        let k = *dims
            .last()
            .ok_or_else(|| ModelError::Candle("linear 的輸入沒有維度".into()))?;
        let rows = x.elem_count() / k.max(1);
        let flat = x.reshape((rows, k)).map_err(ht_infer::candle::inference)?;
        let out = self
            .weight
            .forward(&flat)
            .map_err(ht_infer::candle::inference)?;
        let out = match &self.bias {
            Some(bias) => out
                .broadcast_add(bias)
                .map_err(ht_infer::candle::inference)?,
            None => out,
        };
        reshape_last(out, &dims)
    }
}

fn reshape_last(tensor: Tensor, dims: &[usize]) -> Result<Tensor> {
    let mut out_dims = dims.to_vec();
    if let Some(last) = out_dims.last_mut() {
        let out = tensor.dim(D::Minus1).map_err(ht_infer::candle::inference)?;
        *last = out;
    }
    tensor
        .reshape(out_dims)
        .map_err(ht_infer::candle::inference)
}

/// 量化的詞嵌入查表；與輸出投影共用同一個 [`QMatMul`]。
struct QuantLookup {
    weight: QMatMul,
}

impl Lookup for QuantLookup {
    fn lookup(&self, ids: &Tensor) -> Result<Tensor> {
        let dims = ids.dims().to_vec();
        let tensor = self
            .weight
            .embedding(ids)
            .map_err(ht_infer::candle::inference)?;
        let mut out = dims;
        out.push(tensor.dim(D::Minus1).map_err(ht_infer::candle::inference)?);
        tensor.reshape(out).map_err(ht_infer::candle::inference)
    }
}

/// 一層 pre-LN transformer block。
///
/// 第 0 層的 attention norm 是 `None`：ONNX 圖把 `embeddings.norm` 的輸出
/// 直接餵進第 0 層的 qkv，殘差流是從那份歸一化結果開始的，不能再歸一化
/// 一次。
struct ZhLayer<L> {
    attn_norm: Option<(Tensor, Tensor)>,
    mlp_norm: (Tensor, Tensor),
    in_proj: L,
    out_proj: L,
    mlp_up: L,
    mlp_down: L,
}

impl<L: LinearOp> ZhLayer<L> {
    fn forward(
        &self,
        hidden: &Tensor,
        cos: &Tensor,
        sin: &Tensor,
        mask: &Tensor,
        config: &ZhConfig,
    ) -> Result<Tensor> {
        let (seq, d) = hidden.dims2().map_err(ht_infer::candle::inference)?;
        let normed = match &self.attn_norm {
            Some((weight, bias)) => layer_norm(hidden, weight, bias, LAYER_NORM_EPS)
                .map_err(ht_infer::candle::inference)?,
            None => hidden.clone(),
        };
        let qkv = self.in_proj.apply(&normed)?;
        let head_dim = config.head_dim();
        let shape = (1, seq, config.heads, head_dim);
        let head = |start: usize| -> Result<Tensor> {
            qkv.narrow(1, start, config.hidden)
                .and_then(|t| t.reshape(shape))
                .and_then(|t| t.transpose(1, 2))
                .and_then(|t| t.contiguous())
                .map_err(ht_infer::candle::inference)
        };
        let query = rope(&head(0)?, cos, sin)?;
        let key = rope(&head(config.hidden)?, cos, sin)?;
        let value = head(2 * config.hidden)?;
        let scores = query
            .matmul(&key.transpose(2, 3).map_err(ht_infer::candle::inference)?)
            .and_then(|t| t.affine(ATTENTION_SCALE, 0.0))
            .and_then(|t| t.broadcast_add(mask))
            .map_err(ht_infer::candle::inference)?;
        let scores = softmax(&scores, D::Minus1).map_err(ht_infer::candle::inference)?;
        let context = scores
            .matmul(&value)
            .and_then(|t| t.transpose(1, 2))
            .and_then(|t| t.contiguous())
            .and_then(|t| t.reshape((seq, d)))
            .map_err(ht_infer::candle::inference)?;
        let attended = self.out_proj.apply(&context)?;
        let hidden = (hidden + attended).map_err(ht_infer::candle::inference)?;

        let normed = layer_norm(&hidden, &self.mlp_norm.0, &self.mlp_norm.1, LAYER_NORM_EPS)
            .map_err(ht_infer::candle::inference)?;
        let up = self.mlp_up.apply(&normed)?;
        let gate = up
            .narrow(1, 0, config.ffn)
            .map_err(ht_infer::candle::inference)?;
        let value = up
            .narrow(1, config.ffn, config.ffn)
            .map_err(ht_infer::candle::inference)?;
        let gated = gate
            .gelu_erf()
            .and_then(|t| t.mul(&value))
            .map_err(ht_infer::candle::inference)?;
        let projected = self.mlp_down.apply(&gated)?;
        (hidden + projected).map_err(ht_infer::candle::inference)
    }
}

/// RoPE：前後半互換後取負，與 ONNX 的 `cat(-x2, x1)` 相同。
fn rope(x: &Tensor, cos: &Tensor, sin: &Tensor) -> Result<Tensor> {
    let half = x.dim(D::Minus1).map_err(ht_infer::candle::inference)? / 2;
    let first = x.narrow(3, 0, half).map_err(ht_infer::candle::inference)?;
    let second = x
        .narrow(3, half, half)
        .map_err(ht_infer::candle::inference)?;
    let rotated = Tensor::cat(
        &[second.neg().map_err(ht_infer::candle::inference)?, first],
        3,
    )
    .map_err(ht_infer::candle::inference)?;
    x.broadcast_mul(cos)
        .and_then(|a| rotated.broadcast_mul(sin).and_then(|b| a.add(&b)))
        .map_err(ht_infer::candle::inference)
}

/// 不含權重格式細節的網路；`L` 決定 fp32 或量化。
struct ZhNet<L> {
    config: ZhConfig,
    char_embedding: Box<dyn Lookup>,
    char_out: L,
    base_embedding: Tensor,
    tone_embedding: Tensor,
    type_embedding: Tensor,
    embedding_norm: (Tensor, Tensor),
    layers: Vec<ZhLayer<L>>,
    final_norm: (Tensor, Tensor),
    head_dense: L,
    head_norm: (Tensor, Tensor),
    head_bias: Tensor,
    out_ids: Vec<u32>,
    inv_freq: Tensor,
}

impl<L: LinearOp> ZhNet<L> {
    fn scores(&self, input: &ZhInput<'_>) -> Result<Vec<f32>> {
        let config = &self.config;
        check_input(config, input)?;
        let device = Device::Cpu;
        let seq = input.seq;
        let hidden = config.hidden;
        let index = |values: &[i64]| -> Result<Tensor> {
            let ids: Vec<u32> = values
                .iter()
                .map(|value| {
                    u32::try_from(*value)
                        .map_err(|_| ModelError::Candle(format!("索引 {value} 不是非負整數")))
                })
                .collect::<Result<_>>()?;
            Tensor::from_vec(ids, values.len(), &device).map_err(ht_infer::candle::inference)
        };

        let chars = self.char_embedding.lookup(&index(input.ids)?)?;
        let base = self
            .base_embedding
            .index_select(&index(input.bases)?, 0)
            .map_err(ht_infer::candle::inference)?;
        let tone = self
            .tone_embedding
            .index_select(&index(input.tones)?, 0)
            .map_err(ht_infer::candle::inference)?;
        let sounds = base.add(&tone).map_err(ht_infer::candle::inference)?;
        let types = index(input.types)?;
        let cond = types
            .eq(1u32)
            .and_then(|t| t.reshape((seq, 1)))
            .and_then(|t| t.broadcast_as((seq, hidden)))
            .map_err(ht_infer::candle::inference)?;
        let mut x = cond
            .where_cond(&sounds, &chars)
            .map_err(ht_infer::candle::inference)?;
        let type_embedding = self
            .type_embedding
            .index_select(&types, 0)
            .map_err(ht_infer::candle::inference)?;
        x = x
            .add(&type_embedding)
            .map_err(ht_infer::candle::inference)?;
        x = layer_norm(
            &x,
            &self.embedding_norm.0,
            &self.embedding_norm.1,
            LAYER_NORM_EPS,
        )
        .map_err(ht_infer::candle::inference)?;

        // 位置頻率：freqs = positions × inv_freq，再複製成前後半。
        let positions: Vec<f32> = input
            .positions
            .iter()
            .map(|position| *position as f32)
            .collect();
        let positions =
            Tensor::from_vec(positions, (seq, 1), &device).map_err(ht_infer::candle::inference)?;
        let freqs = positions
            .matmul(&self.inv_freq)
            .map_err(ht_infer::candle::inference)?;
        let half = Tensor::cat(&[&freqs, &freqs], 1).map_err(ht_infer::candle::inference)?;
        let cos = half
            .cos()
            .and_then(|t| t.reshape((1, 1, seq, config.head_dim())))
            .map_err(ht_infer::candle::inference)?;
        let sin = half
            .sin()
            .and_then(|t| t.reshape((1, 1, seq, config.head_dim())))
            .map_err(ht_infer::candle::inference)?;

        let additive: Vec<f32> = input
            .mask
            .iter()
            .map(|attend| if *attend { 0.0 } else { MASK_PENALTY })
            .collect();
        let mask = Tensor::from_vec(additive, (1, 1, seq, seq), &device)
            .map_err(ht_infer::candle::inference)?;

        for layer in &self.layers {
            x = layer.forward(&x, &cos, &sin, &mask, config)?;
        }
        x = layer_norm(&x, &self.final_norm.0, &self.final_norm.1, LAYER_NORM_EPS)
            .map_err(ht_infer::candle::inference)?;

        // 只投影 proj_pos 的列。
        let projected = x
            .index_select(&index(input.proj_pos)?, 0)
            .map_err(ht_infer::candle::inference)?;
        let rows = projected.dims2().map_err(ht_infer::candle::inference)?.0;
        let hidden = self.head_dense.apply(&projected)?;
        let hidden = hidden.gelu_erf().map_err(ht_infer::candle::inference)?;
        let hidden = layer_norm(
            &hidden,
            &self.head_norm.0,
            &self.head_norm.1,
            LAYER_NORM_EPS,
        )
        .map_err(ht_infer::candle::inference)?;
        let logits = self.char_out.apply(&hidden)?;
        let out_ids = Tensor::from_vec(self.out_ids.clone(), self.out_ids.len(), &device)
            .map_err(ht_infer::candle::inference)?;
        let logits = logits
            .index_select(&out_ids, 1)
            .map_err(ht_infer::candle::inference)?;
        let bias = self
            .head_bias
            .index_select(&out_ids, 0)
            .map_err(ht_infer::candle::inference)?;
        let logits = logits
            .broadcast_add(&bias)
            .map_err(ht_infer::candle::inference)?;
        let log_probs = log_softmax(&logits, D::Minus1).map_err(ht_infer::candle::inference)?;

        // GatherND：列索引取 target_node，欄索引取 target_ids，再沿 cols 加總。
        let out_len = config.out_len as i64;
        let flat_index: Vec<i64> = input
            .target_node
            .iter()
            .zip(input.target_ids.iter())
            .map(|(row, token)| row * out_len + token)
            .collect();
        let flat = log_probs
            .reshape((rows * config.out_len,))
            .map_err(ht_infer::candle::inference)?;
        let picked = flat
            .index_select(&index(&flat_index)?, 0)
            .and_then(|t| t.reshape((input.rows, input.cols)))
            .map_err(ht_infer::candle::inference)?;
        picked
            .sum(1)
            .and_then(|t| t.to_vec1::<f32>())
            .map_err(ht_infer::candle::inference)
    }
}

fn check_input(config: &ZhConfig, input: &ZhInput<'_>) -> Result<()> {
    let seq = input.seq;
    if seq == 0 {
        return Err(ModelError::Candle("序列長度是 0".into()));
    }
    for (name, len) in [
        ("ids", input.ids.len()),
        ("bases", input.bases.len()),
        ("tones", input.tones.len()),
        ("types", input.types.len()),
        ("positions", input.positions.len()),
    ] {
        if len != seq {
            return Err(ModelError::Candle(format!(
                "{name} 長度 {len} 與序列長度 {seq} 不符"
            )));
        }
    }
    if input.mask.len() != seq * seq {
        return Err(ModelError::Candle(format!(
            "mask 長度 {} 與 {seq}x{seq} 不符",
            input.mask.len()
        )));
    }
    if input.rows == 0 || input.cols == 0 {
        return Err(ModelError::Candle("候選列或欄數是 0".into()));
    }
    if input.target_node.len() != input.rows * input.cols
        || input.target_ids.len() != input.rows * input.cols
    {
        return Err(ModelError::Candle(
            "target_node／target_ids 長度與列數不符".into(),
        ));
    }
    if input.proj_pos.is_empty() || input.proj_pos.iter().any(|p| *p < 0 || *p as usize >= seq) {
        return Err(ModelError::Candle("proj_pos 超出序列範圍".into()));
    }
    for node in input.target_node {
        if *node < 0 || *node as usize >= input.proj_pos.len() {
            return Err(ModelError::Candle("target_node 超出投影範圍".into()));
        }
    }
    for token in input.target_ids {
        if *token < 0 || *token as usize >= config.out_len {
            return Err(ModelError::Candle("target_ids 超出輸出範圍".into()));
        }
    }
    Ok(())
}

/// 量化權重的注音選字模型；`&self` 可以跨執行緒共用。
pub struct QuantZhSelect {
    config: ZhConfig,
    net: ZhNet<QuantDense>,
    quant: QuantDtype,
}

macro_rules! impl_select {
    ($ty:ty) => {
        impl $ty {
            /// 架構參數。
            pub fn config(&self) -> &ZhConfig {
                &self.config
            }

            /// 一次評分，回傳每個候選列的分數（`log_softmax` 的總和）。
            ///
            /// 列順序是分支優先、再依候選，與 `ht_core::zh::select::prepare`
            /// 的 `target_node` 一致；同一候選在不同分支取最大值。
            pub fn scores(&self, input: &ZhInput<'_>) -> Result<Vec<f32>> {
                self.net.scores(input)
            }
        }
    };
}

impl_select!(QuantZhSelect);

fn zero_bias(hidden: usize) -> Result<Tensor> {
    Tensor::zeros(hidden, candle_core::DType::F32, &Device::Cpu)
        .map_err(ht_infer::candle::inference)
}

fn norm_pair(weight: Tensor) -> Result<(Tensor, Tensor)> {
    let hidden = weight.dim(0).map_err(ht_infer::candle::inference)?;
    Ok((weight, zero_bias(hidden)?))
}

impl QuantZhSelect {
    /// 從 GGUF 載入量化權重；只有非矩陣乘法的張量還原成 fp32。
    pub fn load(weights: &Path) -> Result<Self> {
        let config = ZhConfig::default();
        let mut file = File::open(weights)?;
        let content = gguf_file::Content::read(&mut file).map_err(ht_infer::candle::inference)?;
        let quant = read_quant(&content, weights)?;
        let mut reader = GgufReader::new(&content, file);
        let char_weight = reader.quantized("char_embedding.weight")?;
        let table =
            QMatMul::from_arc(Arc::new(char_weight)).map_err(ht_infer::candle::inference)?;
        let char_embedding: Box<dyn Lookup> = Box::new(QuantLookup {
            weight: table.clone(),
        });
        let char_out = QuantDense {
            weight: table,
            bias: None,
        };
        let mut layers = Vec::with_capacity(config.layers);
        for index in 0..config.layers {
            let prefix = format!("layers.{index}");
            let attn_norm = if index == 0 {
                None
            } else {
                Some(norm_pair(
                    reader.f32(&format!("{prefix}.attn_norm.weight"))?,
                )?)
            };
            layers.push(ZhLayer {
                attn_norm,
                mlp_norm: norm_pair(reader.f32(&format!("{prefix}.mlp_norm.weight"))?)?,
                in_proj: QuantDense {
                    weight: reader.qmatmul(&format!("{prefix}.in_proj.weight"))?,
                    bias: None,
                },
                out_proj: QuantDense {
                    weight: reader.qmatmul(&format!("{prefix}.out_proj.weight"))?,
                    bias: None,
                },
                mlp_up: QuantDense {
                    weight: reader.qmatmul(&format!("{prefix}.mlp_up.weight"))?,
                    bias: None,
                },
                mlp_down: QuantDense {
                    weight: reader.qmatmul(&format!("{prefix}.mlp_down.weight"))?,
                    bias: None,
                },
            });
        }
        let net = ZhNet {
            config,
            char_embedding,
            char_out,
            base_embedding: reader.f32("base_embedding.weight")?,
            tone_embedding: reader.f32("tone_embedding.weight")?,
            type_embedding: reader.f32("type_embedding.weight")?,
            embedding_norm: norm_pair(reader.f32("embedding_norm.weight")?)?,
            layers,
            final_norm: norm_pair(reader.f32("final_norm.weight")?)?,
            head_dense: QuantDense {
                weight: reader.qmatmul("head.dense.weight")?,
                bias: None,
            },
            head_norm: norm_pair(reader.f32("head.norm.weight")?)?,
            head_bias: reader.f32("head.bias")?,
            out_ids: read_out_ids(&reader.f32("char_out_ids")?)?,
            inv_freq: reader.f32("rope_inv_freq")?,
        };
        Ok(Self { config, net, quant })
    }

    /// 量化等級。
    pub fn quant(&self) -> QuantDtype {
        self.quant
    }
}

fn read_out_ids(tensor: &Tensor) -> Result<Vec<u32>> {
    let values = tensor
        .to_dtype(candle_core::DType::F32)
        .and_then(|t| t.flatten_all())
        .and_then(|t| t.to_vec1::<f32>())
        .map_err(ht_infer::candle::inference)?;
    values
        .into_iter()
        .map(|value| {
            if value < 0.0 || value.fract() != 0.0 {
                return Err(ModelError::Candle(format!("out_ids 含非整數 {value}")));
            }
            u32::try_from(value as u64)
                .map_err(|_| ModelError::Candle(format!("out_ids 超出範圍：{value}")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_input() -> ZhInput<'static> {
        // `prepare()` 的 basic 案例：
        // 前文「一二」、讀音 a b、候選「三四」「五あ」。
        static IDS: [i64; 9] = [1, 8, 9, 2, 0, 0, 3, 10, 12];
        static BASES: [i64; 9] = [0, 0, 0, 0, 2, 3, 0, 0, 0];
        static TONES: [i64; 9] = [0, 0, 0, 0, 1, 1, 0, 0, 0];
        static TYPES: [i64; 9] = [0, 0, 0, 0, 1, 1, 0, 2, 2];
        static POSITIONS: [i64; 9] = [0, 1, 2, 3, 4, 5, 6, 7, 7];
        static MASK: [bool; 81] = {
            let mut mask = [false; 81];
            let mut q = 0;
            while q < 5 {
                let mut a = 0;
                while a <= q {
                    mask[q * 9 + a] = true;
                    a += 1;
                }
                q += 1;
            }
            while q < 9 {
                let mut a = 0;
                while a < 5 {
                    mask[q * 9 + a] = true;
                    a += 1;
                }
                q += 1;
            }
            mask[5 * 9 + 5] = true;
            mask[6 * 9 + 5] = true;
            mask[6 * 9 + 6] = true;
            mask[7 * 9 + 5] = true;
            mask[7 * 9 + 6] = true;
            mask[7 * 9 + 7] = true;
            mask[8 * 9 + 5] = true;
            mask[8 * 9 + 6] = true;
            mask[8 * 9 + 8] = true;
            mask
        };
        ZhInput {
            seq: 9,
            ids: &IDS,
            bases: &BASES,
            tones: &TONES,
            types: &TYPES,
            positions: &POSITIONS,
            mask: &MASK,
            proj_pos: &[6, 7, 8],
            target_node: &[0, 1, 0, 2],
            target_ids: &[4, 5, 6, 12],
            rows: 2,
            cols: 2,
        }
    }

    #[test]
    fn weights_path_only_accepts_quantized_files() {
        if std::env::var_os(WEIGHTS_ENV).is_some() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("ht-zh-weights-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 只有 safetensors 時不算有權重：推論不再讀 fp32。
        let fp32 = dir.join("model.safetensors");
        std::fs::write(&fp32, b"st").unwrap();
        assert_eq!(weights_path(&dir), None);

        // 通用 `model.gguf` 單獨存在時可用；出貨 Q8_0 存在時優先於通用名。
        let generic = dir.join(DEFAULT_QUANT_FILE);
        std::fs::write(&generic, b"gguf").unwrap();
        assert_eq!(weights_path(&dir), Some(generic));
        let gguf = dir.join(DEFAULT_Q8_0_FILE);
        std::fs::write(&gguf, b"gguf").unwrap();
        assert_eq!(weights_path(&dir), Some(gguf));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn config_matches_manifest() {
        let config = ZhConfig::default();
        assert_eq!(config.head_dim(), 64);
        assert_eq!(config.vocab_size - config.out_len, 6);
    }

    #[test]
    fn invalid_input_is_rejected() {
        let mut input = reference_input();
        input.mask = &[true; 4];
        let err = check_input(&ZhConfig::default(), &input).unwrap_err();
        assert!(err.to_string().contains("mask"), "{err}");
    }
}
