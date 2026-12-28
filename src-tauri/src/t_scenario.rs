//! Scene clustering: semantic scene buckets over the CLIP image embeddings.
//!
//! Large photo libraries do not organise "things" with a raw similarity graph:
//! near-neighbour chains fuse half of a shoot-heavy library into one giant
//! component, and tiny local clusters let several scenes claim the same label.
//! The pipeline here mirrors what large photo managers do instead:
//!
//! 1. **Taxonomy classification, not pairwise clustering.** Every photo is
//!    scored against a curated two-level label taxonomy (families -> labels,
//!    Chinese display names) using a prompt ensemble per label. Two photos land
//!    in the same scene because they matched the same *kind of place or
//!    subject*, never because a path of near neighbours connected them.
//! 2. **Open-set rejection.** A photo joins a label only when that label
//!    stands out from the photo's own score distribution (z-score). Photos
//!    that match nothing in the taxonomy stay unassigned instead of being
//!    forced into a wrong scene.
//! 3. **Recursive splitting of oversized buckets.** A label bucket larger than
//!    the scene size budget is bisected (deterministic spherical 2-means) until
//!    every piece is a coherent sub-scene. Each piece is named by its best
//!    label, or else by the bucket label plus a qualifier label from another
//!    family ("人体艺术 · 黑白照片"); sibling pieces never share a qualifier.
//! 4. Sticky persistence: reviewed or renamed scenes survive re-clustering
//!    verbatim, exactly like reviewed persons do.

use rusqlite::Connection;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{Emitter, Manager};

/// Set by `cancel_scene_index`; checked between batches and clustering steps.
static SCENE_CANCEL: AtomicBool = AtomicBool::new(false);

pub fn cancel_scene_index() {
    SCENE_CANCEL.store(true, Ordering::SeqCst);
}

fn is_cancelled() -> bool {
    SCENE_CANCEL.load(Ordering::SeqCst)
}

fn emit_progress(app: &tauri::AppHandle, phase: &str, current: usize, total: usize) {
    let _ = app.emit(
        "scene_progress",
        serde_json::json!({ "phase": phase, "current": current, "total": total }),
    );
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SceneCluster {
    pub id: u64,
    pub name: String,
    /// 0 = user-authored, 1 = auto (zero-shot label or fallback).
    pub name_source: i64,
    pub reviewed: bool,
    pub photo_count: i64,
    pub cover_file_id: i64,
    /// Base64 JPEG of the cover photo's thumbnail, ready for `data:` URLs.
    pub thumbnail: Option<String>,
}

// ---------------------------------------------------------------------------
// Label taxonomy
// ---------------------------------------------------------------------------

/// One zero-shot scene label: a stable key, the family it belongs to (a
/// qualifier is never picked from the same family as the bucket label, so
/// "泳装比基尼 · 泳衣" style near-duplicates cannot happen), the Chinese display
/// name and the English noun phrase the prompts are built from.
struct SceneLabelDef {
    key: &'static str,
    family: &'static str,
    zh: &'static str,
    base: &'static str,
}

const fn label(
    key: &'static str,
    family: &'static str,
    zh: &'static str,
    base: &'static str,
) -> SceneLabelDef {
    SceneLabelDef {
        key,
        family,
        zh,
        base,
    }
}

/// The scene taxonomy. Keys and display names must stay unique — a test
/// guards that — because the display name is what the scene grid shows and
/// what the persistence layer de-duplicates.
const SCENE_LABEL_DEFS: &[SceneLabelDef] = &[
    // ---- landscape · 自然风光 ----
    label("mountains", "landscape", "山脉", "mountains and a mountain range"),
    label("beach", "landscape", "海滩", "a sandy beach with the sea"),
    label("ocean", "landscape", "大海", "the ocean and ocean waves"),
    label("forest", "landscape", "森林", "a forest with tall trees"),
    label("flower_field", "landscape", "花田", "a field of blooming flowers"),
    label("flowers", "landscape", "花卉", "close-up flowers and plants"),
    label("sunset", "landscape", "日落日出", "a sunset or sunrise sky"),
    label("night_sky", "landscape", "星空", "a starry night sky"),
    label("snow", "landscape", "雪景", "snow covered scenery"),
    label("lake", "landscape", "湖泊", "a calm lake"),
    label("river", "landscape", "河流", "a river stream"),
    label("waterfall", "landscape", "瀑布", "a waterfall"),
    label("desert", "landscape", "沙漠", "a desert with sand dunes"),
    label("autumn", "landscape", "秋景", "autumn trees with fallen leaves"),
    label("blossom", "landscape", "樱花", "cherry blossoms in spring"),
    label("grassland", "landscape", "草原", "a wide grassy meadow"),
    label("jungle", "landscape", "雨林", "a tropical jungle"),
    label("cave", "landscape", "洞穴", "a cave"),
    label("fog", "landscape", "云雾", "a misty foggy landscape"),
    label("rainbow", "landscape", "彩虹", "a rainbow over the landscape"),
    // ---- city · 城市建筑 ----
    label("city_street", "city", "城市街道", "a city street with buildings"),
    label("skyline", "city", "城市天际线", "a city skyline panorama"),
    label("night_city", "city", "城市夜景", "a city skyline at night with lights"),
    label("building", "city", "建筑", "a building or architecture"),
    label("bridge", "city", "桥梁", "a bridge"),
    label("temple", "city", "寺庙", "a Chinese temple or pagoda"),
    label("church", "city", "教堂", "a church or cathedral"),
    label("castle", "city", "城堡", "a castle or palace"),
    label("tower", "city", "高塔", "a tower or skyscraper"),
    label("alley", "city", "小巷", "a narrow alley"),
    label("city_park", "city", "公园", "a city park with trees"),
    label("plaza", "city", "广场", "a public square plaza"),
    label("neon_street", "city", "霓虹街景", "a street at night with neon lights"),
    label("station", "city", "车站机场", "a train station or airport"),
    label("countryside", "city", "乡村田园", "a countryside village or farm"),
    label("fountain", "city", "喷泉", "a fountain in a plaza"),
    // ---- indoor · 室内空间 ----
    label("bedroom", "indoor", "卧室", "a bedroom"),
    label("living_room", "indoor", "客厅", "a living room"),
    label("kitchen", "indoor", "厨房", "a kitchen"),
    label("bathroom", "indoor", "浴室", "a bathroom with a bathtub"),
    label("hotel_room", "indoor", "酒店房间", "a hotel bedroom"),
    label("office", "indoor", "办公室", "an office room"),
    label("restaurant", "indoor", "餐厅", "a restaurant interior"),
    label("cafe", "indoor", "咖啡馆", "a coffee shop interior"),
    label("mall", "indoor", "商场", "a shopping mall interior"),
    label("library", "indoor", "图书馆", "a library with books"),
    label("gym", "indoor", "健身房", "a gym interior"),
    label("classroom", "indoor", "教室", "a classroom"),
    label("studio", "indoor", "摄影棚", "a photo studio with softbox lights"),
    label("bar", "indoor", "酒吧", "a bar with drinks"),
    label("stairs", "indoor", "楼梯", "a staircase"),
    label("corridor", "indoor", "走廊", "a corridor hallway"),
    label("greenhouse", "indoor", "温室花房", "a greenhouse conservatory"),
    label("pool_indoor", "indoor", "泳池", "a swimming pool"),
    // ---- food · 美食饮品 ----
    label("food_table", "food", "一桌美食", "a table full of food dishes"),
    label("dish", "food", "料理", "a plated dish of food"),
    label("dessert", "food", "甜点", "a dessert cake"),
    label("coffee", "food", "咖啡", "a cup of coffee"),
    label("tea", "food", "茶饮", "a cup of tea"),
    label("drink", "food", "饮品酒水", "a glass of drink"),
    label("fruit", "food", "水果", "fresh fruits"),
    label("barbecue", "food", "烧烤", "barbecue grill"),
    label("sushi", "food", "寿司", "sushi"),
    label("breakfast", "food", "早餐", "a breakfast table"),
    // ---- animal · 动物 ----
    label("cat", "animal", "猫", "a cat"),
    label("dog", "animal", "狗", "a dog"),
    label("pet", "animal", "宠物", "a pet animal"),
    label("wildlife", "animal", "野生动物", "a wild animal"),
    label("bird", "animal", "鸟类", "a bird"),
    label("fish", "animal", "鱼类", "a fish underwater"),
    label("horse", "animal", "马", "a horse"),
    label("insect", "animal", "昆虫", "an insect or butterfly"),
    // ---- people · 人物人像 ----
    label("portrait_closeup", "people", "人像特写", "a close-up portrait of a person's face"),
    label("portrait_half", "people", "半身人像", "a half body portrait of a person"),
    label("portrait_full", "people", "全身人像", "a full body portrait of a person"),
    label("selfie", "people", "自拍", "a selfie photo"),
    label("group_photo", "people", "多人合影", "a group photo of several people"),
    label("couple", "people", "情侣", "a couple in love"),
    label("baby", "people", "婴幼儿", "a baby or toddler"),
    label("wedding", "people", "婚礼", "a wedding ceremony"),
    label("family", "people", "家庭", "a family photo"),
    label("crowd", "people", "人群", "a crowd of people"),
    label("street_snap", "people", "街头抓拍", "a candid street photo of people"),
    label("silhouette", "people", "剪影", "a silhouette of a person"),
    label("back_view", "people", "背影", "a photo of a person seen from behind"),
    label("mirror_selfie", "people", "镜面自拍", "a mirror selfie"),
    label("child", "people", "儿童", "a child"),
    label("man", "people", "男性人像", "a portrait of a man"),
    label("woman", "people", "女性人像", "a portrait of a woman"),
    label("elderly", "people", "老人", "an elderly person portrait"),
    label("makeup", "people", "妆面", "a close-up of makeup on a face"),
    label("hairstyle", "people", "发型", "a hairstyle photo"),
    label("smile", "people", "笑容", "a smiling face"),
    label("stage_person", "people", "舞台人物", "a person on stage"),
    label("sport_person", "people", "运动人像", "a person doing sports"),
    // ---- fashion · 时尚写真 ----
    label("glamour", "fashion", "写真佳人", "a glamour portrait photo of a woman"),
    label("boudoir", "fashion", "私房写真", "a boudoir photography photo in lingerie"),
    label("lingerie", "fashion", "内衣写真", "a lingerie photoshoot"),
    label("bikini", "fashion", "泳装比基尼", "a woman in a bikini swimsuit"),
    label("stockings", "fashion", "丝袜高跟", "a woman wearing stockings and high heels"),
    label("cosplay", "fashion", "角色扮演", "a cosplay costume photo"),
    label("uniform", "fashion", "制服职业", "a woman in a business suit or uniform"),
    label("artistic_nude", "fashion", "人体艺术", "an artistic nude fine art photograph"),
    label("fitness_body", "fashion", "健身身材", "a fitness body photo in a gym"),
    label("street_fashion", "fashion", "时尚街拍", "a fashion street style photo"),
    label("studio_portrait", "fashion", "沙龙写真", "a studio portrait photoshoot"),
    label("editorial", "fashion", "时尚大片", "a fashion magazine editorial photo"),
    label("swimwear", "fashion", "泳衣", "a swimwear photo"),
    label("evening_gown", "fashion", "礼服", "a woman in an evening gown"),
    label("casual_wear", "fashion", "休闲穿搭", "a casual outfit photo"),
    label("traditional", "fashion", "传统服饰", "a traditional costume photo"),
    label("feet", "fashion", "足部特写", "a close-up photo of feet"),
    label("heels", "fashion", "高跟鞋", "a close-up photo of high heels"),
    // ---- style · 影调风格 ----
    label("black_white", "style", "黑白照片", "a black and white photograph"),
    label("film", "style", "胶片照片", "a film photo with grain"),
    label("dark_mood", "style", "暗调照片", "a low key dark moody photo"),
    label("bright_airy", "style", "高调明亮", "a bright airy high key photo"),
    // ---- activity · 活动运动 ----
    label("party", "activity", "聚会庆祝", "a party or celebration"),
    label("sports", "activity", "运动健身", "sports and fitness"),
    label("yoga", "activity", "瑜伽", "a yoga pose"),
    label("swimming", "activity", "游泳", "a person swimming in water"),
    label("running", "activity", "跑步", "a person running"),
    label("cycling", "activity", "骑行", "a person riding a bicycle"),
    label("concert", "activity", "演唱会", "a concert stage with lights"),
    label("fireworks", "activity", "节庆烟花", "fireworks at night"),
    label("wedding_dress", "activity", "婚纱照", "a bride in a wedding dress"),
    label("spa", "activity", "水疗按摩", "a spa massage scene"),
    label("cooking", "activity", "烹饪", "cooking in the kitchen"),
    label("reading", "activity", "阅读", "a person reading a book"),
    // ---- object · 物品静物 ----
    label("still_life", "object", "静物", "a still life photo of objects"),
    label("book", "object", "书籍", "a book"),
    label("clothing", "object", "服饰物品", "clothing and accessories"),
    label("jewelry", "object", "珠宝首饰", "jewelry and accessories"),
    label("vase_flowers", "object", "瓶插花", "flowers in a vase"),
    label("candle", "object", "蜡烛", "a lit candle"),
    label("toy", "object", "玩具", "a toy"),
    label("phone", "object", "手机", "a smartphone"),
    label("interior_decor", "object", "家居装饰", "home decor"),
    label("mirror", "object", "镜子", "a mirror"),
    // ---- screen · 屏幕文档 ----
    label("screenshot", "screen", "屏幕截图", "a screenshot of a computer or phone screen"),
    label("game_screenshot", "screen", "游戏画面", "a video game screenshot"),
    label("meme", "screen", "表情包梗图", "an internet meme image"),
    label("document", "screen", "文档纸张", "a paper document or book page"),
    label("qr_code", "screen", "二维码", "a QR code"),
    label("chart", "screen", "图表", "a chart or graph"),
    label("chat", "screen", "聊天记录", "a chat conversation screenshot"),
    label("web_page", "screen", "网页", "a web page screenshot"),
    // ---- transport · 交通出行 ----
    label("car", "transport", "汽车", "a car"),
    label("car_interior", "transport", "车内", "a car interior"),
    label("train", "transport", "火车", "a train"),
    label("airplane", "transport", "飞机", "an airplane"),
    label("boat", "transport", "船", "a boat on the water"),
    label("bicycle", "transport", "自行车", "a bicycle"),
    label("road", "transport", "公路", "a long empty road"),
    // ---- art · 艺术创作 ----
    label("painting", "art", "绘画", "a painting artwork"),
    label("sculpture", "art", "雕塑", "a sculpture"),
    label("graffiti", "art", "涂鸦", "graffiti street art"),
    label("illustration", "art", "插画", "an illustration or drawing"),
    label("calligraphy", "art", "书法", "Chinese calligraphy"),
    label("tattoo", "art", "纹身", "a tattoo close-up"),
    label("neon", "art", "霓虹灯", "neon lights"),
];

fn label_count() -> usize {
    SCENE_LABEL_DEFS.len()
}

fn label_zh(index: usize) -> &'static str {
    SCENE_LABEL_DEFS
        .get(index)
        .map_or("", |definition| definition.zh)
}

fn label_key(index: usize) -> &'static str {
    SCENE_LABEL_DEFS
        .get(index)
        .map_or("", |definition| definition.key)
}

fn label_family(index: usize) -> &'static str {
    SCENE_LABEL_DEFS
        .get(index)
        .map_or("", |definition| definition.family)
}

/// Prompt ensemble for one label. CLIP's zero-shot accuracy depends on the
/// wording, and averaging a handful of templates is the standard prompt
/// ensemble trick (Radford et al., 2021) that removes the bias of any single
/// template. The Chinese template lets the multilingual text encoder score the
/// label in its own language.
fn label_prompts(definition: &SceneLabelDef) -> [String; 4] {
    [
        format!("a photo of {}", definition.base),
        format!("a photograph of {}", definition.base),
        format!("a high quality photo of {}", definition.base),
        format!("一张{}的照片", definition.zh),
    ]
}

// ---------------------------------------------------------------------------
// Label space and classification
// ---------------------------------------------------------------------------

/// The label text embeddings for one embedding dimension (L2-normalized).
struct LabelSpace {
    vectors: Vec<Vec<f32>>,
}

impl LabelSpace {
    fn len(&self) -> usize {
        self.vectors.len()
    }

    /// Cosine scores of one (normalized) photo vector against every label.
    fn scores(&self, vector: &[f32]) -> Vec<f32> {
        self.vectors
            .iter()
            .map(|label| dot(vector, label))
            .collect()
    }
}

fn dot(left: &[f32], right: &[f32]) -> f32 {
    left.iter().zip(right.iter()).map(|(a, b)| a * b).sum()
}

fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        for v in vec.iter_mut() {
            *v /= norm;
        }
    }
}

/// Build the label matrix for `dim` with the text encoder. Prompt vectors are
/// cached inside the engine, so a second run in the same process is free.
fn build_label_space(
    engine: &mut crate::t_ai::AiEngine,
    dim: usize,
) -> Result<LabelSpace, String> {
    let mut vectors = Vec::with_capacity(label_count());
    for definition in SCENE_LABEL_DEFS {
        let mut sum = vec![0.0_f32; dim];
        let mut used = 0usize;
        for text in label_prompts(definition) {
            let (vector, norm) = engine.cached_text_vector(&text)?;
            if vector.len() != dim || norm <= f32::EPSILON {
                continue;
            }
            for (slot, value) in sum.iter_mut().zip(vector.iter()) {
                *slot += value / norm;
            }
            used += 1;
        }
        if used == 0 {
            return Err(format!(
                "scene label '{}' has no usable text embedding",
                definition.key
            ));
        }
        l2_normalize(&mut sum);
        vectors.push(sum);
    }
    Ok(LabelSpace { vectors })
}

/// Zero-shot score summary for one photo. A photo can belong to several
/// scenes at once — a black-and-white beach photo is both "黑白照片" and
/// "海滩" — so every label that clears the acceptance bar is kept, not only
/// the winner.
struct PhotoLabel {
    /// Index into `SCENE_LABEL_DEFS`: the strongest label, the photo's
    /// primary bucket.
    best: usize,
    /// Standard deviations the best label sits above the photo's own mean
    /// label score: a per-photo measure of how clearly one label wins.
    standout: f32,
    /// Other labels that also clear the acceptance bar, strongest first.
    extras: Vec<usize>,
}

/// A photo joins a label only when that label stands out from the rest of the
/// photo's own score distribution by this many standard deviations. Using the
/// per-photo z-score keeps the decision independent of the encoder's absolute
/// cosine scale; photos whose scores are flat match nothing in the taxonomy
/// and stay unassigned instead of being forced into a wrong scene.
const SCENE_ACCEPT_Z: f32 = 2.5;

/// Upper bound on how many scenes one photo may join: membership is a
/// semantic "also appears in", not every label that grazes the bar.
const SCENE_MAX_LABELS: usize = 3;

fn photo_label(vector: &[f32], space: &LabelSpace, accept_z: f32) -> PhotoLabel {
    let mut scores: Vec<f32> = Vec::with_capacity(space.len());
    let mut sum = 0.0_f32;
    let mut sum_sq = 0.0_f32;
    let mut best = 0usize;
    let mut best_score = f32::MIN;
    for (index, label) in space.vectors.iter().enumerate() {
        let score = dot(vector, label);
        scores.push(score);
        sum += score;
        sum_sq += score * score;
        if score > best_score {
            best_score = score;
            best = index;
        }
    }
    let count = space.len().max(1) as f32;
    let mean = sum / count;
    let variance = (sum_sq / count - mean * mean).max(0.0);
    let std = variance.sqrt();
    let standout = if variance > f32::EPSILON {
        (best_score - mean) / std
    } else {
        0.0
    };
    let mut extras: Vec<usize> = Vec::new();
    if standout >= accept_z && std > f32::EPSILON {
        let mut order: Vec<usize> = (0..scores.len()).filter(|&index| index != best).collect();
        order.sort_by(|&left, &right| scores[right].total_cmp(&scores[left]).then(left.cmp(&right)));
        for index in order {
            if extras.len() + 1 >= SCENE_MAX_LABELS {
                break;
            }
            if (scores[index] - mean) / std >= accept_z {
                extras.push(index);
            } else {
                // Sorted strongest first: nothing after this clears the bar.
                break;
            }
        }
    }
    PhotoLabel {
        best,
        standout,
        extras,
    }
}

/// Score every photo against the label matrix (parallel over photo chunks).
fn classify_photos(vectors: &[SceneVector], space: &LabelSpace, accept_z: f32) -> Vec<PhotoLabel> {
    let n = vectors.len();
    let workers = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(4)
        .clamp(1, 8)
        .min(n.max(1));
    let chunk = n.div_ceil(workers);
    let mut scored: Vec<PhotoLabel> = Vec::with_capacity(n);
    scored.resize_with(n, || PhotoLabel {
        best: 0,
        standout: f32::MIN,
        extras: Vec::new(),
    });
    std::thread::scope(|scope| {
        for (chunk_index, out) in scored.chunks_mut(chunk).enumerate() {
            let start = chunk_index * chunk;
            let part = &vectors[start..start + out.len()];
            scope.spawn(move || {
                for (slot, vector) in out.iter_mut().zip(part.iter()) {
                    *slot = photo_label(&vector.vec, space, accept_z);
                }
            });
        }
    });
    scored
}

/// `Phase` of the score that decides "does this photo belong to a label?":
/// the photo's standout z-score.
///
/// The fraction is clamped into range before the conversion, so the float →
/// index truncation is exact and the sign cannot be lost.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn percentile(sorted: &[f32], fraction: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) as f32 * fraction.clamp(0.0, 1.0)).round() as usize;
    sorted.get(index).copied().unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Bucket splitting
// ---------------------------------------------------------------------------

/// A label bucket larger than this is split into coherent sub-scenes. The
/// budget scales with the library (about one sixtieth of the photos) and is
/// clamped so tiny libraries still show whole buckets and huge ones do not
/// turn into one card with 50,000 photos.
fn scene_size_budget(total: usize) -> usize {
    (total / 60).clamp(600, 2500)
}

/// Hard stops for the recursive bisection.
const SCENE_MAX_SPLIT_DEPTH: usize = 6;
/// Buckets below this size are never split (not worth a second scene).
const SCENE_MIN_SPLIT: usize = 160;
/// A bisection whose smaller side has fewer members than this is refused: it
/// would carve off a sliver instead of a coherent sub-scene.
const SCENE_MIN_PIECE: usize = 40;

fn centroid_of(members: &[usize], vectors: &[SceneVector], dim: usize) -> Vec<f32> {
    let mut sum = vec![0.0_f32; dim];
    for &member in members {
        if let Some(vector) = vectors.get(member) {
            for (slot, value) in sum.iter_mut().zip(vector.vec.iter()) {
                *slot += value;
            }
        }
    }
    l2_normalize(&mut sum);
    sum
}

fn cosine_to(vector: &[f32], direction: &[f32]) -> f32 {
    dot(vector, direction)
}

/// Deterministic spherical 2-means on the members of one bucket.
///
/// Seeding uses the diameter heuristic: the first seed is the member farthest
/// from the bucket centroid, the second the member farthest from the first.
/// Both seeds and every assignment step are order-stable, so re-running the
/// clustering produces the same sub-scenes. Returns `None` when the bucket
/// cannot be split into two non-empty parts.
fn bisect(members: &[usize], vectors: &[SceneVector]) -> Option<(Vec<usize>, Vec<usize>)> {
    if members.len() < 2 {
        return None;
    }
    let dim = vectors.get(*members.first()?)?.vec.len();
    let centroid = centroid_of(members, vectors, dim);
    let mut first_seed = members.first().copied()?;
    let mut lowest = f32::INFINITY;
    for &member in members {
        let similarity = cosine_to(&vectors[member].vec, &centroid);
        if similarity < lowest {
            lowest = similarity;
            first_seed = member;
        }
    }
    let mut second_seed = members.first().copied()?;
    let mut lowest = f32::INFINITY;
    for &member in members {
        let similarity = cosine_to(&vectors[member].vec, &vectors[first_seed].vec);
        if similarity < lowest {
            lowest = similarity;
            second_seed = member;
        }
    }
    if first_seed == second_seed {
        return None;
    }
    let mut left_center = vectors[first_seed].vec.clone();
    let mut right_center = vectors[second_seed].vec.clone();
    let mut left: Vec<usize> = Vec::new();
    let mut right: Vec<usize> = Vec::new();
    let mut previous: Vec<bool> = Vec::new();
    for _ in 0..8 {
        left.clear();
        right.clear();
        let mut left_sum = vec![0.0_f32; dim];
        let mut right_sum = vec![0.0_f32; dim];
        let mut assignment: Vec<bool> = Vec::with_capacity(members.len());
        for &member in members {
            let vector = &vectors[member].vec;
            let to_left = cosine_to(vector, &left_center) >= cosine_to(vector, &right_center);
            assignment.push(to_left);
            if to_left {
                left.push(member);
                for (slot, value) in left_sum.iter_mut().zip(vector.iter()) {
                    *slot += value;
                }
            } else {
                right.push(member);
                for (slot, value) in right_sum.iter_mut().zip(vector.iter()) {
                    *slot += value;
                }
            }
        }
        if left.is_empty() || right.is_empty() {
            return None;
        }
        if !previous.is_empty() && assignment == previous {
            break;
        }
        previous = assignment;
        l2_normalize(&mut left_sum);
        l2_normalize(&mut right_sum);
        left_center = left_sum;
        right_center = right_sum;
    }
    Some((left, right))
}

/// Split a bucket into pieces no larger than `budget`, recursively and
/// deterministically.
fn split_to_budget(
    members: Vec<usize>,
    vectors: &[SceneVector],
    budget: usize,
    depth: usize,
    out: &mut Vec<Vec<usize>>,
) {
    if members.len() <= budget
        || depth >= SCENE_MAX_SPLIT_DEPTH
        || members.len() < SCENE_MIN_SPLIT
    {
        out.push(members);
        return;
    }
    match bisect(&members, vectors) {
        Some((left, right))
            if left.len() >= SCENE_MIN_PIECE && right.len() >= SCENE_MIN_PIECE =>
        {
            split_to_budget(left, vectors, budget, depth + 1, out);
            split_to_budget(right, vectors, budget, depth + 1, out);
        }
        _ => out.push(members),
    }
}

/// A machine cluster ready to persist: member file ids plus the auto name and
/// the label it was built from.
///
/// `members` is the full membership list (a photo can be in several scenes);
/// `primary_members` is the subset whose own best label is this scene, kept in
/// `afiles.scene_id` as the legacy single-scene pointer.
struct MachineCluster {
    members: Vec<i64>,
    primary_members: Vec<i64>,
    name: Option<String>,
    label_key: Option<String>,
    label_score: Option<f32>,
}

/// How much better than the bucket label another label must score on a split
/// piece's centroid before the piece is named after that label directly.
const SCENE_RENAME_MARGIN: f32 = 0.002;

fn argmax(values: &[f32]) -> usize {
    let mut best = 0usize;
    let mut best_value = f32::MIN;
    for (index, &value) in values.iter().enumerate() {
        if value > best_value {
            best_value = value;
            best = index;
        }
    }
    best
}

/// Name every piece of one bucket.
///
/// A bucket that was not split keeps its label name. A split piece is named by
/// the strongest label that is not the bucket label when it clearly beats it,
/// otherwise by the bucket label plus the best qualifier label from another
/// family. Qualifiers are handed out largest piece first and never reused, so
/// siblings always carry different names.
fn name_leaves(
    bucket: usize,
    leaves: Vec<Vec<usize>>,
    vectors: &[SceneVector],
    space: &LabelSpace,
) -> Vec<MachineCluster> {
    let dim = space.vectors.first().map_or(0, Vec::len);
    let single = leaves.len() == 1;
    let mut order: Vec<usize> = (0..leaves.len()).collect();
    order.sort_by_key(|&index| std::cmp::Reverse(leaves[index].len()));
    let mut used: HashSet<String> = HashSet::new();
    let mut clusters = Vec::with_capacity(leaves.len());
    for leaf_index in order {
        let members = &leaves[leaf_index];
        let centroid = centroid_of(members, vectors, dim);
        let scores = space.scores(&centroid);
        let parent_score = scores.get(bucket).copied().unwrap_or(0.0);
        let mut chosen: Option<(usize, String)> = None;
        if single {
            chosen = Some((bucket, label_zh(bucket).to_string()));
        }
        if chosen.is_none() {
            let best = argmax(&scores);
            if best != bucket {
                let name = label_zh(best).to_string();
                if scores[best] >= parent_score + SCENE_RENAME_MARGIN && !used.contains(&name) {
                    chosen = Some((best, name));
                }
            }
        }
        if chosen.is_none() {
            let mut candidates: Vec<usize> = (0..space.len())
                .filter(|&index| label_family(index) != label_family(bucket))
                .collect();
            candidates.sort_by(|&left, &right| {
                scores[right]
                    .total_cmp(&scores[left])
                    .then(left.cmp(&right))
            });
            for index in candidates {
                let name = format!("{} · {}", label_zh(bucket), label_zh(index));
                if !used.contains(&name) {
                    chosen = Some((index, name));
                    break;
                }
            }
        }
        let (label_index, name) = chosen.unwrap_or((bucket, label_zh(bucket).to_string()));
        used.insert(name.clone());
        let member_ids: Vec<i64> = members
            .iter()
            .filter_map(|&member| vectors.get(member).map(|vector| vector.file_id))
            .collect();
        clusters.push(MachineCluster {
            primary_members: member_ids.clone(),
            members: member_ids,
            name: Some(name),
            label_key: Some(label_key(label_index).to_string()),
            label_score: scores.get(label_index).copied(),
        });
    }
    clusters
}

// ---------------------------------------------------------------------------
// Vectors, persistence and commands
// ---------------------------------------------------------------------------

fn visible_conditions() -> String {
    format!(
        "{} AND {} AND {}",
        crate::t_sqlite::AFile::album_filter_sql("a"),
        crate::t_sqlite::AFile::search_exclusion_condition("b"),
        crate::t_sqlite::AFile::live_photo_companion_exclusion_condition(),
    )
}

/// Compute CLIP embeddings for every visible photo that lacks one.
/// Returns the number of embeddings produced; failures are skipped so one
/// broken thumbnail never stops the run.
fn backfill_scene_embeddings(app: &tauri::AppHandle, conn: &Connection) -> Result<usize, String> {
    let sql = format!(
        "SELECT a.id
         FROM afiles a
         JOIN afolders b ON b.id = a.folder_id
         WHERE a.embeds IS NULL {}
         ORDER BY a.id ASC",
        visible_conditions()
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<i64> = stmt
        .query_map([], |row| row.get::<_, i64>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let total = rows.len();
    let mut produced = 0usize;
    for (done, file_id) in rows.into_iter().enumerate() {
        if is_cancelled() {
            break;
        }
        let thumb = crate::t_sqlite::AThumb::fetch(file_id)
            .ok()
            .flatten()
            .and_then(|thumb| thumb.thumb_data);
        let result = match thumb {
            Some(bytes) => crate::t_ai_batch::encode_image_from_bytes(app, bytes),
            None => Err("no thumbnail".to_string()),
        };
        if let Ok(embedding) = result {
            if crate::t_sqlite::AFile::update_embedding(file_id, embedding).is_ok() {
                produced += 1;
            }
        }
        if done % 25 == 0 || done + 1 == total {
            emit_progress(app, "embedding", done + 1, total);
        }
    }
    Ok(produced)
}

/// A parsed photo vector for clustering.
struct SceneVector {
    file_id: i64,
    vec: Vec<f32>,
}

/// Load every visible photo that has an embedding, normalized, grouped by
/// embedding dimension (a mixed-dimension library clusters per dimension).
fn load_scene_vectors(conn: &Connection) -> Result<Vec<Vec<SceneVector>>, String> {
    let sql = format!(
        "SELECT a.id, a.embeds
         FROM afiles a
         JOIN afolders b ON b.id = a.folder_id
         WHERE a.embeds IS NOT NULL {}
         ORDER BY a.id ASC",
        visible_conditions()
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<(i64, Vec<u8>)> = stmt
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut by_dim: HashMap<usize, Vec<SceneVector>> = HashMap::new();
    for (file_id, blob) in rows {
        if blob.len() % 4 != 0 {
            continue;
        }
        let mut vec: Vec<f32> = blob
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        l2_normalize(&mut vec);
        by_dim
            .entry(vec.len())
            .or_default()
            .push(SceneVector { file_id, vec });
    }
    // Largest group first: the dominant model covers (almost) every photo.
    let mut groups: Vec<Vec<SceneVector>> = by_dim.into_values().collect();
    groups.sort_by_key(|group| std::cmp::Reverse(group.len()));
    Ok(groups)
}

/// Snapshot of the reviewed scenes and their members, taken before the reset.
struct ReviewedSnapshot {
    scenes: Vec<(i64, Option<String>, i64, Option<i64>)>,
    members: Vec<(i64, i64)>,
}

fn snapshot_reviewed(conn: &Connection) -> Result<ReviewedSnapshot, String> {
    let scenes: Vec<(i64, Option<String>, i64, Option<i64>)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, name, COALESCE(name_source, 1), reviewed_at
                 FROM scenes
                 WHERE reviewed_at IS NOT NULL",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
    };
    let members: Vec<(i64, i64)> = {
        let mut stmt = conn
            .prepare(
                "SELECT m.file_id, m.scene_id FROM scene_members m
                 JOIN scenes s ON s.id = m.scene_id
                 WHERE s.reviewed_at IS NOT NULL",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    Ok(ReviewedSnapshot { scenes, members })
}

/// Insert one scene's membership rows into `scene_members`.
fn insert_scene_members(conn: &Connection, scene_id: i64, members: &[i64]) -> Result<(), String> {
    for chunk in members.chunks(400) {
        let rows = vec!["(?, ?)"; chunk.len()].join(",");
        let sql = format!("INSERT OR IGNORE INTO scene_members (scene_id, file_id) VALUES {rows}");
        let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::with_capacity(chunk.len() * 2);
        for file_id in chunk {
            params_vec.push(Box::new(scene_id));
            params_vec.push(Box::new(*file_id));
        }
        conn.execute(&sql, rusqlite::params_from_iter(params_vec.iter().map(|b| b.as_ref())))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Point `afiles.scene_id` (the single-scene compatibility pointer) at
/// `scene_id` for the given photos.
fn set_primary_scene(conn: &Connection, scene_id: i64, members: &[i64]) -> Result<(), String> {
    for chunk in members.chunks(500) {
        let mut placeholders = Vec::with_capacity(chunk.len());
        let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(scene_id)];
        for file_id in chunk {
            placeholders.push("?");
            params_vec.push(Box::new(*file_id));
        }
        let sql = format!(
            "UPDATE afiles SET scene_id = ?1 WHERE id IN ({})",
            placeholders.join(",")
        );
        conn.execute(&sql, rusqlite::params_from_iter(params_vec.iter().map(|b| b.as_ref())))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Persist machine clusters with the sticky-reviewed guarantee: reviewed
/// scenes are recreated verbatim (same id, name, marker, members); everything
/// else is rebuilt from the machine output.
fn persist_scene_clusters(
    conn: &Connection,
    reviewed: &ReviewedSnapshot,
    machine: &[MachineCluster],
) -> Result<usize, String> {
    conn.execute("BEGIN TRANSACTION", []).map_err(|e| e.to_string())?;
    let fail = |conn: &Connection, error: String| -> String {
        let _ = conn.execute("ROLLBACK", []);
        error
    };
    let reviewed_members: std::collections::HashSet<i64> =
        reviewed.members.iter().map(|(file_id, _)| *file_id).collect();

    let reset = conn
        .execute("UPDATE afiles SET scene_id = NULL", [])
        .and_then(|_| conn.execute("DELETE FROM scene_members", []))
        .and_then(|_| conn.execute("DELETE FROM scenes", []));
    if let Err(error) = reset {
        return Err(fail(conn, error.to_string()));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Reviewed scenes first, verbatim, so machine ids cannot collide.
    for (id, name, name_source, reviewed_at) in &reviewed.scenes {
        let result = conn.execute(
            "INSERT INTO scenes (id, name, name_source, reviewed_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, name, name_source, reviewed_at, now],
        );
        if let Err(error) = result {
            return Err(fail(conn, error.to_string()));
        }
    }
    // `assigned` counts distinct photos, not memberships: with multi-label
    // scenes one photo can be in several scenes at once.
    let mut assigned: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for (file_id, scene_id) in &reviewed.members {
        let result = conn
            .execute(
                "INSERT OR IGNORE INTO scene_members (scene_id, file_id) VALUES (?1, ?2)",
                rusqlite::params![scene_id, file_id],
            )
            .and_then(|_| {
                conn.execute(
                    "UPDATE afiles SET scene_id = ?1 WHERE id = ?2",
                    rusqlite::params![scene_id, file_id],
                )
            });
        if let Err(error) = result {
            return Err(fail(conn, error.to_string()));
        }
        assigned.insert(*file_id);
    }
    // Machine clusters: de-duplicate auto names (naming already hands out
    // distinct qualifiers, this is the last line of defence), skip members
    // that belong to a reviewed scene (a human decision is never recomputed).
    let mut used_names: HashMap<String, usize> = HashMap::new();
    for cluster in machine {
        let members: Vec<i64> = cluster
            .members
            .iter()
            .copied()
            .filter(|file_id| !reviewed_members.contains(file_id))
            .collect();
        if members.len() < 3 {
            continue;
        }
        let mut name = cluster.name.clone();
        if let Some(base) = name.clone() {
            let count = used_names.entry(base.clone()).or_default();
            *count += 1;
            if *count > 1 {
                name = Some(format!("{base} {}", *count));
            }
        }
        // Prefer a cover whose thumbnail already exists so the scene grid
        // renders instantly; fall back to the lowest member id (its cover
        // then generates on demand through the thumb:// protocol).
        let cover = members
            .iter()
            .copied()
            .find(|file_id| {
                crate::t_sqlite::AThumb::fetch(*file_id)
                    .ok()
                    .flatten()
                    .map(|thumb| thumb.thumb_data.is_some())
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| members.iter().copied().min().unwrap_or(0));
        let result = conn.execute(
            "INSERT INTO scenes (name, name_source, reviewed_at, cover_file_id, created_at, label_key, label_score)
             VALUES (?1, 1, NULL, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                name,
                cover,
                now,
                cluster.label_key,
                cluster.label_score
            ],
        );
        let scene_id = match result {
            Ok(_) => conn.last_insert_rowid(),
            Err(error) => return Err(fail(conn, error.to_string())),
        };
        if let Err(error) = insert_scene_members(conn, scene_id, &members) {
            return Err(fail(conn, error));
        }
        let member_set: std::collections::HashSet<i64> = members.iter().copied().collect();
        let primary: Vec<i64> = cluster
            .primary_members
            .iter()
            .copied()
            .filter(|file_id| member_set.contains(file_id))
            .collect();
        if let Err(error) = set_primary_scene(conn, scene_id, &primary) {
            return Err(fail(conn, error));
        }
        assigned.extend(members.iter().copied());
    }
    if let Err(error) = conn.execute("COMMIT", []) {
        return Err(fail(conn, error.to_string()));
    }
    Ok(assigned.len())
}

/// Group one dimension's vectors into named scene clusters.
///
/// Every photo is classified once. Its strongest label forms the primary
/// bucket; the labels that also clear the acceptance bar become secondary
/// memberships after the buckets are split, joining the sub-scene whose
/// centroid the photo resembles most. That is how one photo can appear in
/// several scenes ("黑白照片" and "海滩") without changing the bucket a scene
/// was built from.
fn cluster_group(
    group: &[SceneVector],
    space: &LabelSpace,
    accept_z: f32,
) -> (Vec<MachineCluster>, usize, Vec<PhotoLabel>) {
    let scored = classify_photos(group, space, accept_z);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); space.len()];
    let mut secondary: Vec<Vec<usize>> = vec![Vec::new(); space.len()];
    let mut unlabeled = 0usize;
    for (photo, label) in scored.iter().enumerate() {
        if label.standout < accept_z {
            unlabeled += 1;
            continue;
        }
        if let Some(bucket) = buckets.get_mut(label.best) {
            bucket.push(photo);
        }
        for &extra in &label.extras {
            if let Some(target) = secondary.get_mut(extra) {
                target.push(photo);
            }
        }
    }
    let dim = space.vectors.first().map_or(0, Vec::len);
    let budget = scene_size_budget(group.len());
    let mut clusters: Vec<MachineCluster> = Vec::new();
    for (bucket, bucket_members) in buckets.iter_mut().enumerate() {
        if bucket_members.len() < 3 {
            continue;
        }
        let members = std::mem::take(bucket_members);
        let mut leaves: Vec<Vec<usize>> = Vec::new();
        split_to_budget(members, group, budget, 0, &mut leaves);
        let centroids: Vec<Vec<f32>> = leaves
            .iter()
            .map(|leaf| centroid_of(leaf, group, dim))
            .collect();
        let mut bucket_clusters = name_leaves(bucket, leaves, group, space);
        for &photo in &secondary[bucket] {
            let vector = &group[photo].vec;
            let mut best_leaf = 0usize;
            let mut best_similarity = f32::MIN;
            for (index, centroid) in centroids.iter().enumerate() {
                let similarity = dot(vector, centroid);
                if similarity > best_similarity {
                    best_similarity = similarity;
                    best_leaf = index;
                }
            }
            if let Some(cluster) = bucket_clusters.get_mut(best_leaf) {
                let file_id = group[photo].file_id;
                if !cluster.members.contains(&file_id) {
                    cluster.members.push(file_id);
                }
            }
        }
        clusters.extend(bucket_clusters);
    }
    (clusters, unlabeled, scored)
}

/// Full re-cluster run: backfill embeddings, classify photos into the label
/// taxonomy, split oversized buckets, persist the scenes.
pub fn recluster_scenes(
    app: &tauri::AppHandle,
    _threshold: Option<f32>,
    _auto_calibrate: Option<bool>,
) -> Result<(usize, usize), String> {
    SCENE_CANCEL.store(false, Ordering::SeqCst);
    let conn = crate::t_sqlite::open_conn()?;

    emit_progress(app, "embedding", 0, 0);
    backfill_scene_embeddings(app, &conn)?;
    if is_cancelled() {
        return Ok((0, 0));
    }

    let groups = load_scene_vectors(&conn)?;
    let reviewed = snapshot_reviewed(&conn)?;
    let mut machine: Vec<MachineCluster> = Vec::new();
    if let Some(dominant) = groups.iter().find(|group| !group.is_empty()) {
        let dim = dominant[0].vec.len();
        let space = {
            let state = app.state::<crate::t_ai::AiState>();
            let mut engine = state
                .0
                .lock()
                .map_err(|_| "AI engine lock poisoned".to_string())?;
            build_label_space(&mut engine, dim)
                .map_err(|error| format!("Scene labels unavailable: {error}"))?
        };
        crate::t_log::info(
            "scene",
            &format!(
                "label taxonomy: {} labels, {} families",
                label_count(),
                SCENE_LABEL_DEFS
                    .iter()
                    .map(|definition| definition.family)
                    .collect::<std::collections::HashSet<_>>()
                    .len()
            ),
        );
        for group in &groups {
            if group.is_empty() || group[0].vec.len() != dim {
                continue;
            }
            if is_cancelled() {
                return Ok((0, 0));
            }
            emit_progress(app, "clustering", 0, group.len());
            let (clusters, unlabeled, scored) = cluster_group(group, &space, SCENE_ACCEPT_Z);
            let mut standouts: Vec<f32> = scored.iter().map(|label| label.standout).collect();
            standouts.sort_by(|left, right| left.total_cmp(right));
            let multi_label = scored
                .iter()
                .filter(|label| label.standout >= SCENE_ACCEPT_Z && !label.extras.is_empty())
                .count();
            let memberships: usize = clusters.iter().map(|cluster| cluster.members.len()).sum();
            crate::t_log::info(
                "scene",
                &format!(
                    "classified {} photos into {} scenes ({} multi-label photos, {} memberships, {} unlabeled; standout z p10={:.2} p50={:.2} p90={:.2})",
                    group.len(),
                    clusters.len(),
                    multi_label,
                    memberships,
                    unlabeled,
                    percentile(&standouts, 0.10),
                    percentile(&standouts, 0.50),
                    percentile(&standouts, 0.90),
                ),
            );
            machine.extend(clusters);
            emit_progress(app, "clustering", group.len(), group.len());
        }
        emit_progress(app, "naming", 1, 1);
    }

    machine.sort_by_key(|cluster| std::cmp::Reverse(cluster.members.len()));
    let assigned = persist_scene_clusters(&conn, &reviewed, &machine)?;
    let scenes = machine
        .iter()
        .filter(|cluster| {
            cluster.members.len() >= 3
                && cluster
                    .members
                    .iter()
                    .any(|id| !reviewed.members.iter().any(|(file_id, _)| file_id == id))
        })
        .count();
    Ok((scenes, assigned))
}

/// Scene clusters for the UI, sorted largest first.
pub fn get_scene_clusters() -> Result<Vec<SceneCluster>, String> {
    let conn = crate::t_sqlite::open_conn()?;
    get_scene_clusters_on_conn(&conn)
}

pub fn get_scene_clusters_on_conn(conn: &Connection) -> Result<Vec<SceneCluster>, String> {
    let visible = visible_conditions();
    // Cover preference: a stored cover whose thumbnail exists wins (instant
    // render); otherwise the first member that has a thumbnail; otherwise the
    // stored/first member as before (its thumbnail streams in on demand via
    // the thumb:// protocol's generate-on-request path).
    let has_thumb = "EXISTS (SELECT 1 FROM athumbs t WHERE t.file_id = {file} \
                     AND t.error_code = 0 AND t.thumb_data IS NOT NULL)";
    let sql = format!(
        "SELECT s.id, s.name, COALESCE(s.name_source, 1), s.reviewed_at,
                (SELECT COUNT(*) FROM scene_members m
                 JOIN afiles a ON a.id = m.file_id
                 JOIN afolders b ON b.id = a.folder_id
                 WHERE m.scene_id = s.id {visible}) AS photo_count,
                COALESCE(
                    CASE WHEN s.cover_file_id IS NOT NULL AND {has_thumb_cover}
                         THEN s.cover_file_id END,
                    (SELECT a.id FROM scene_members m
                     JOIN afiles a ON a.id = m.file_id
                     JOIN afolders b ON b.id = a.folder_id
                     WHERE m.scene_id = s.id {visible} AND {has_thumb_member}
                     ORDER BY a.id ASC LIMIT 1),
                    s.cover_file_id,
                    (SELECT a.id FROM scene_members m
                     JOIN afiles a ON a.id = m.file_id
                     JOIN afolders b ON b.id = a.folder_id
                     WHERE m.scene_id = s.id {visible}
                     ORDER BY a.id ASC LIMIT 1),
                    0) AS cover_file_id
         FROM scenes s
         ORDER BY photo_count DESC, s.id ASC",
        visible = visible,
        has_thumb_cover = has_thumb.replace("{file}", "s.cover_file_id"),
        has_thumb_member = has_thumb.replace("{file}", "a.id"),
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter(|(_, _, _, _, photo_count, _)| *photo_count > 0)
        .map(|(id, name, name_source, reviewed_at, photo_count, cover_file_id)| {
            SceneCluster {
                id: id.max(0) as u64,
                name: name.unwrap_or_default(),
                name_source,
                reviewed: reviewed_at.is_some(),
                photo_count,
                cover_file_id: cover_file_id.max(0),
                // Thumbnails are no longer inlined: the grid streams covers
                // through thumb://, so a fresh cluster list stays a few KB
                // regardless of library size.
                thumbnail: None,
            }
        })
        .collect())
}

pub fn rename_scene(scene_id: i64, name: String) -> Result<(), String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("Scene name must not be empty".to_string());
    }
    let conn = crate::t_sqlite::open_conn()?;
    conn.execute(
        "UPDATE scenes SET name = ?1, name_source = 0 WHERE id = ?2",
        rusqlite::params![name, scene_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn confirm_scene(scene_id: i64) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let conn = crate::t_sqlite::open_conn()?;
    conn.execute(
        "UPDATE scenes SET reviewed_at = ?1 WHERE id = ?2",
        rusqlite::params![now, scene_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    /// (id, name, reviewed_at, label_key) as read back from `scenes`.
    type SceneRow = (i64, Option<String>, Option<i64>, Option<String>);

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE scenes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT, name_source INTEGER NOT NULL DEFAULT 1,
                reviewed_at INTEGER, cover_file_id INTEGER,
                created_at INTEGER NOT NULL DEFAULT 0,
                label_key TEXT, label_score REAL);
             CREATE TABLE albums (id INTEGER PRIMARY KEY, name TEXT, path TEXT, file_types INTEGER DEFAULT 7, small_image_filter INTEGER DEFAULT 0, excluded_folders TEXT DEFAULT '[]');
             CREATE TABLE afolders (id INTEGER PRIMARY KEY, album_id INTEGER, name TEXT, path TEXT, is_excluded_from_search INTEGER DEFAULT 0);
             CREATE TABLE afiles (id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT, taken_date INTEGER, file_type INTEGER DEFAULT 1, width INTEGER DEFAULT 0, height INTEGER DEFAULT 0, live_photo_video_id INTEGER, is_excluded_from_search INTEGER DEFAULT 0, metadata_pending INTEGER DEFAULT 0, is_offline INTEGER DEFAULT 0, duration REAL DEFAULT 0, embeds BLOB, scene_id INTEGER);
             CREATE TABLE athumbs (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER NOT NULL UNIQUE, error_code INTEGER NOT NULL DEFAULT 0, thumb_data BLOB, thumb_size INTEGER);
             CREATE TABLE scene_members (scene_id INTEGER NOT NULL, file_id INTEGER NOT NULL, PRIMARY KEY (scene_id, file_id));",
        )
        .unwrap();
        conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'lib', 'D:/lib')", [])
            .unwrap();
        conn.execute("INSERT INTO afolders (id, album_id, path) VALUES (1, 1, 'D:/lib/A')", [])
            .unwrap();
        conn
    }

    fn store(conn: &Connection, id: i64, vec: &[f32]) {
        let mut bytes = Vec::with_capacity(vec.len() * 4);
        for value in vec {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        conn.execute(
            "INSERT INTO afiles (id, folder_id, embeds) VALUES (?1, 1, ?2)",
            params![id, bytes],
        )
        .unwrap();
    }

    /// One-hot label space: label i is the unit vector e_i, so a photo vector
    /// built from e_i + noise always has label i as its clear winner and the
    /// label scores are exactly the vector components.
    fn one_hot_space() -> LabelSpace {
        let count = label_count();
        let vectors = (0..count)
            .map(|index| {
                let mut vec = vec![0.0_f32; count];
                vec[index] = 1.0;
                vec
            })
            .collect();
        LabelSpace { vectors }
    }

    fn label_index(key: &str) -> usize {
        SCENE_LABEL_DEFS
            .iter()
            .position(|definition| definition.key == key)
            .unwrap()
    }

    /// Photo id for the nth synthetic photo (no dangerous `as` cast in the
    /// gate-counted test target).
    fn photo_id(index: usize) -> i64 {
        i64::try_from(index).unwrap_or(0)
    }

    fn scene_vector(file_id: i64, vec: Vec<f32>) -> SceneVector {
        let mut vec = vec;
        l2_normalize(&mut vec);
        SceneVector { file_id, vec }
    }

    #[test]
    fn label_taxonomy_keys_names_and_families_are_sane() {
        let mut keys = HashSet::new();
        let mut names = HashSet::new();
        for definition in SCENE_LABEL_DEFS {
            assert!(keys.insert(definition.key), "duplicate key {}", definition.key);
            assert!(names.insert(definition.zh), "duplicate name {}", definition.zh);
            assert!(!definition.base.is_empty());
            assert!(
                definition.base.is_ascii(),
                "English base phrase expected for {}",
                definition.key
            );
        }
        assert!(SCENE_LABEL_DEFS.len() >= 120, "the taxonomy should be broad");
        assert!(
            SCENE_LABEL_DEFS
                .iter()
                .filter(|definition| definition.family == "fashion")
                .count()
                >= 12,
            "genre-level labels are what makes the fashion-heavy libraries work"
        );
    }

    #[test]
    fn prompt_ensemble_covers_english_and_chinese() {
        let definition = &SCENE_LABEL_DEFS[0];
        let prompts = label_prompts(definition);
        assert!(prompts[0].starts_with("a photo of "));
        assert!(prompts.iter().all(|prompt| !prompt.is_empty()));
        assert!(prompts[3].contains(definition.zh));
    }

    #[test]
    fn classification_accepts_a_clear_winner_and_rejects_a_flat_score() {
        let space = one_hot_space();
        let count = label_count();
        let mut clear = vec![0.0_f32; count];
        clear[7] = 0.9;
        let winner = photo_label(&clear, &space, SCENE_ACCEPT_Z);
        assert_eq!(winner.best, 7);
        assert!(winner.standout >= SCENE_ACCEPT_Z, "standout {}", winner.standout);
        assert!(winner.extras.is_empty(), "one clear label has no secondary labels");

        // Flat scores: the same weight everywhere matches no single label.
        let flat = vec![1.0_f32; count];
        let rejected = photo_label(&flat, &space, SCENE_ACCEPT_Z);
        assert!(rejected.standout < SCENE_ACCEPT_Z);
        assert!(rejected.extras.is_empty());
    }

    /// A photo that strongly matches two labels is kept in both: the stronger
    /// label is the primary bucket, the other is a secondary membership.
    #[test]
    fn a_photo_can_match_several_labels() {
        let space = one_hot_space();
        let count = label_count();
        let cat = label_index("cat");
        let black_white = label_index("black_white");
        let beach = label_index("beach");
        let mut vector = vec![0.0_f32; count];
        vector[cat] = 0.7;
        vector[black_white] = 0.7;
        let scored = photo_label(&vector, &space, SCENE_ACCEPT_Z);
        assert!(scored.standout >= SCENE_ACCEPT_Z);
        assert!(scored.best == cat || scored.best == black_white);
        assert_eq!(scored.extras.len(), 1, "the other label is a secondary match");
        assert!(scored.extras.contains(if scored.best == cat { &black_white } else { &cat }));

        // A single dominant label yields no extras, and a weak third label is
        // dropped by the cap.
        let mut three = vec![0.0_f32; count];
        three[cat] = 0.8;
        three[black_white] = 0.6;
        three[beach] = 0.6;
        let capped = photo_label(&three, &space, SCENE_ACCEPT_Z);
        assert_eq!(capped.best, cat);
        assert_eq!(capped.extras.len(), SCENE_MAX_LABELS - 1);
        let mut one = vec![0.0_f32; count];
        one[cat] = 1.0;
        assert!(photo_label(&one, &space, SCENE_ACCEPT_Z).extras.is_empty());
    }

    /// Multi-label photos land in every matching bucket, not only their
    /// primary one, and the same photo is never listed twice in one scene.
    #[test]
    fn multi_label_photos_join_every_matching_scene() {
        let space = one_hot_space();
        let count = label_count();
        let cat = label_index("cat");
        let black_white = label_index("black_white");
        let mut group = Vec::new();
        // 6 photos match both labels (primary cat, secondary black_white).
        for index in 0..6usize {
            let mut vec = vec![0.0_f32; count];
            vec[cat] = 0.7;
            vec[black_white] = 0.7;
            group.push(scene_vector(photo_id(index) + 1, vec));
        }
        // 6 photos only cat.
        for index in 0..6usize {
            let mut vec = vec![0.0_f32; count];
            vec[cat] = 0.8;
            group.push(scene_vector(photo_id(index) + 101, vec));
        }
        // 6 photos only black_white.
        for index in 0..6usize {
            let mut vec = vec![0.0_f32; count];
            vec[black_white] = 0.8;
            group.push(scene_vector(photo_id(index) + 201, vec));
        }
        let (clusters, unlabeled, _) = cluster_group(&group, &space, SCENE_ACCEPT_Z);
        assert_eq!(unlabeled, 0);
        let cat_cluster = clusters
            .iter()
            .find(|cluster| cluster.label_key.as_deref() == Some("cat"))
            .expect("cat scene");
        let bw_cluster = clusters
            .iter()
            .find(|cluster| cluster.label_key.as_deref() == Some("black_white"))
            .expect("black and white scene");
        assert_eq!(cat_cluster.members.len(), 12);
        assert_eq!(bw_cluster.members.len(), 12);
        assert_eq!(cat_cluster.primary_members.len(), 12);
        assert_eq!(
            bw_cluster.primary_members.len(),
            6,
            "only the black-and-white photos are primary there"
        );
        // The shared photos are in both scenes, each exactly once.
        let shared: Vec<i64> = (1..=6).collect();
        for file_id in &shared {
            assert!(cat_cluster.members.contains(file_id));
            assert!(bw_cluster.members.contains(file_id));
            assert_eq!(
                bw_cluster.members.iter().filter(|id| *id == file_id).count(),
                1,
                "no duplicate membership rows"
            );
        }
        // Memberships exceed photos: that is the point of multi-label scenes.
        let memberships: usize = clusters.iter().map(|cluster| cluster.members.len()).sum();
        assert_eq!(memberships, 24);
    }

    #[test]
    fn oversized_buckets_split_and_siblings_get_distinct_qualifiers() {
        let space = one_hot_space();
        let count = label_count();
        let nude = label_index("artistic_nude");
        let beach = label_index("beach");
        let black_white = label_index("black_white");
        // 200 photos: all clearly "人体艺术", half with a beach direction and
        // half with a black-and-white direction in the residual.
        let mut group = Vec::new();
        for index in 0..200usize {
            let accent = if index < 100 { beach } else { black_white };
            let mut vec = vec![0.0_f32; count];
            vec[nude] = 0.85;
            vec[accent] = 0.15 + 0.01 * (index % 5) as f32;
            group.push(scene_vector(photo_id(index) + 1, vec));
        }
        // Budget 120 < 200 forces one bisection into two pieces of 100.
        let mut leaves: Vec<Vec<usize>> = Vec::new();
        split_to_budget((0..group.len()).collect(), &group, 120, 0, &mut leaves);
        assert_eq!(leaves.len(), 2, "an oversized bucket splits in two");
        let named = name_leaves(nude, leaves, &group, &space);
        assert_eq!(named.len(), 2);
        let names: HashSet<String> = named
            .iter()
            .filter_map(|cluster| cluster.name.clone())
            .collect();
        assert_eq!(names.len(), 2, "sibling qualifiers must differ: {names:?}");
        assert!(names.iter().all(|name| name.contains("人体艺术")));
        assert!(names.iter().any(|name| name.contains("海滩") || name.contains("黑白照片")));
        // Every member is persisted exactly once.
        let total: usize = named.iter().map(|cluster| cluster.members.len()).sum();
        assert_eq!(total, 200);
    }

    /// A bucket that fits the budget is one scene, and `cluster_group`
    /// classifies whole photos into label buckets without an AI engine.
    #[test]
    fn cluster_group_buckets_photos_by_their_best_label() {
        let space = one_hot_space();
        let count = label_count();
        let cat = label_index("cat");
        let beach = label_index("beach");
        let mut group = Vec::new();
        for index in 0..30usize {
            let mut vec = vec![0.0_f32; count];
            vec[cat] = 0.9;
            vec[beach] = 0.02 * (index % 3) as f32;
            group.push(scene_vector(photo_id(index) + 1, vec));
        }
        let (clusters, unlabeled, _) = cluster_group(&group, &space, SCENE_ACCEPT_Z);
        assert_eq!(unlabeled, 0);
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].name.as_deref(), Some("猫"));
        assert_eq!(clusters[0].members.len(), 30);
    }

    #[test]
    fn a_bucket_below_the_budget_keeps_its_label_name() {
        let space = one_hot_space();
        let count = label_count();
        let cat = label_index("cat");
        let mut group = Vec::new();
        for index in 0..42usize {
            let mut vec = vec![0.0_f32; count];
            vec[cat] = 0.9;
            vec[index % count] += 0.05;
            group.push(scene_vector(photo_id(index) + 1, vec));
        }
        let clusters = cluster_group(&group, &space, SCENE_ACCEPT_Z).0;
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].name.as_deref(), Some("猫"));
        assert_eq!(clusters[0].label_key.as_deref(), Some("cat"));
        assert_eq!(clusters[0].members.len(), 42);
    }

    #[test]
    fn bisect_is_deterministic_and_never_empty() {
        let dim = 8usize;
        let mut group = Vec::new();
        for index in 0..40usize {
            let mut vec = vec![0.01_f32; dim];
            vec[index % 2] += 1.0;
            group.push(scene_vector(photo_id(index) + 1, vec));
        }
        let members: Vec<usize> = (0..group.len()).collect();
        let first = bisect(&members, &group).unwrap();
        let second = bisect(&members, &group).unwrap();
        assert_eq!(first, second, "bisection must be deterministic");
        assert_eq!(first.0.len() + first.1.len(), 40);
        assert!(!first.0.is_empty() && !first.1.is_empty());
    }

    #[test]
    fn scene_size_budget_scales_and_clamps() {
        assert_eq!(scene_size_budget(2_000), 600);
        assert_eq!(scene_size_budget(60_000), 1000);
        assert_eq!(scene_size_budget(200_000), 2500);
    }

    #[test]
    fn persistence_is_sticky_for_reviewed_scenes() {
        let conn = fixture();
        // A reviewed scene with members survives the machine rebuild.
        conn.execute(
            "INSERT INTO scenes (id, name, name_source, reviewed_at, created_at)
             VALUES (7, '我的场景', 0, 12345, 1)",
            [],
        )
        .unwrap();
        for id in 1..=3 {
            let mut vec = vec![0.0_f32; 8];
            vec[0] = 1.0;
            store(&conn, id, &vec);
            conn.execute("UPDATE afiles SET scene_id = 7 WHERE id = ?1", params![id])
                .unwrap();
            conn.execute(
                "INSERT INTO scene_members (scene_id, file_id) VALUES (7, ?1)",
                params![id],
            )
            .unwrap();
        }
        let reviewed = snapshot_reviewed(&conn).unwrap();
        assert_eq!(reviewed.scenes.len(), 1);
        assert_eq!(reviewed.members.len(), 3);
        for id in 4..=6 {
            let mut vec = vec![0.0_f32; 8];
            vec[1] = 1.0;
            store(&conn, id, &vec);
        }

        // The machine proposes a cluster that contains a reviewed member; the
        // reviewed member must not be reassigned.
        let machine = vec![MachineCluster {
            members: vec![2, 4, 5, 6],
            primary_members: vec![4, 5, 6],
            name: Some("海滩".to_string()),
            label_key: Some("beach".to_string()),
            label_score: Some(0.31),
        }];
        let assigned = persist_scene_clusters(&conn, &reviewed, &machine).unwrap();
        assert_eq!(assigned, 6, "3 reviewed members kept + machine members 4,5,6 assigned");
        let scenes: Vec<SceneRow> = conn
            .prepare("SELECT id, name, reviewed_at, label_key FROM scenes ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(scenes.len(), 2, "reviewed scene recreated + one machine scene");
        let reviewed_row = scenes.iter().find(|(id, _, _, _)| *id == 7).unwrap();
        assert_eq!(reviewed_row.1.as_deref(), Some("我的场景"), "name and marker verbatim");
        assert_eq!(reviewed_row.2, Some(12345));
        assert_eq!(reviewed_row.3, None, "reviewed scenes carry no machine label");
        let kept: i64 = conn
            .query_row("SELECT COUNT(*) FROM afiles WHERE scene_id = 7", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 3, "reviewed scene keeps all its members");
        let machine_row = scenes.iter().find(|(id, _, _, _)| *id != 7).unwrap();
        assert_eq!(machine_row.1.as_deref(), Some("海滩"));
        assert_eq!(machine_row.3.as_deref(), Some("beach"));
        let stored_label: Option<String> = conn
            .query_row(
                "SELECT label_key FROM scenes WHERE id = ?1",
                [machine_row.0],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_label.as_deref(), Some("beach"));
        let machine_members: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM scene_members WHERE scene_id = ?1",
                [machine_row.0],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(machine_members, 3, "photo 2 stays in its reviewed scene only");
        let primary_only: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM afiles WHERE scene_id = ?1",
                [machine_row.0],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(primary_only, 3, "the legacy pointer lands on primary members");
    }

    #[test]
    fn duplicate_auto_names_are_still_numbered() {
        let conn = fixture();
        let reviewed = snapshot_reviewed(&conn).unwrap();
        let machine = vec![
            MachineCluster {
                members: vec![1, 2, 3],
                primary_members: vec![1, 2, 3],
                name: Some("海滩".to_string()),
                label_key: Some("beach".to_string()),
                label_score: None,
            },
            MachineCluster {
                members: vec![4, 5, 6],
                primary_members: vec![4, 5, 6],
                name: Some("海滩".to_string()),
                label_key: Some("beach".to_string()),
                label_score: None,
            },
        ];
        for id in 1..=6 {
            let mut vec = vec![0.0_f32; 8];
            vec[0] = 1.0;
            store(&conn, id, &vec);
        }
        persist_scene_clusters(&conn, &reviewed, &machine).unwrap();
        let names: Vec<String> = conn
            .prepare("SELECT name FROM scenes ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(names, vec!["海滩", "海滩 2"]);
    }

    #[test]
    fn get_scene_clusters_orders_by_size_and_counts_members() {
        let conn = fixture();
        conn.execute(
            "INSERT INTO scenes (id, name, name_source, cover_file_id, created_at)
             VALUES (1, '海滩', 1, 1, 1), (2, '美食', 1, 5, 1)",
            [],
        )
        .unwrap();
        for id in 1..=4 {
            let mut vec = vec![0.0_f32; 8];
            vec[0] = 1.0;
            store(&conn, id, &vec);
            conn.execute(
                "INSERT INTO scene_members (scene_id, file_id) VALUES (1, ?1)",
                params![id],
            )
            .unwrap();
        }
        for id in 5..=6 {
            let mut vec = vec![0.0_f32; 8];
            vec[1] = 1.0;
            store(&conn, id, &vec);
            conn.execute(
                "INSERT INTO scene_members (scene_id, file_id) VALUES (2, ?1)",
                params![id],
            )
            .unwrap();
        }
        let clusters = get_scene_clusters_on_conn(&conn).unwrap();
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].photo_count, 4);
        assert_eq!(clusters[0].name, "海滩");
        assert_eq!(clusters[0].cover_file_id, 1);
        assert!(!clusters[0].reviewed);
        assert_eq!(clusters[1].photo_count, 2);
    }

    /// The cover prefers a member whose thumbnail already exists: a cover
    /// without one used to render as "no cover" until its thumbnail happened
    /// to be generated.
    #[test]
    fn cover_prefers_member_with_thumbnail() {
        let conn = fixture();
        conn.execute(
            "INSERT INTO scenes (id, name, name_source, cover_file_id, created_at)
             VALUES (1, '海滩', 1, 1, 1)",
            [],
        )
        .unwrap();
        for id in 1..=3 {
            conn.execute(
                "INSERT INTO afiles (id, folder_id, scene_id) VALUES (?1, 1, 1)",
                params![id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO scene_members (scene_id, file_id) VALUES (1, ?1)",
                params![id],
            )
            .unwrap();
        }
        // Only member 2 has a thumbnail; member 1 is the stored cover.
        conn.execute(
            "INSERT INTO athumbs (file_id, error_code, thumb_data) VALUES (2, 0, ?1)",
            params![b"jpeg".as_slice()],
        )
        .unwrap();
        let clusters = get_scene_clusters_on_conn(&conn).unwrap();
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].cover_file_id, 2);
        // A failed thumbnail does not count as an existing one.
        conn.execute("UPDATE athumbs SET error_code = 1 WHERE file_id = 2", [])
            .unwrap();
        let clusters = get_scene_clusters_on_conn(&conn).unwrap();
        assert_eq!(clusters[0].cover_file_id, 1);
    }
}
