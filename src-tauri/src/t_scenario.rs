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
//! 3. **Multi-label membership.** A photo belongs to up to three labels
//!    (`SCENE_MAX_LABELS`); its strongest one is its primary bucket, the
//!    others are secondary memberships. Membership lives in `scene_members`,
//!    so one photo can appear in several scenes ("黑白照片" and "海滩").
//! 4. **Evidence-only names for big buckets.** A bucket is one scene named
//!    after its label; a bucket larger than the size budget is subdivided by
//!    the consensus of the members' own secondary labels — a label carried by
//!    enough of the bucket's photos becomes `"主标签 · 次标签"`, everything
//!    else stays in the bucket's base scene. Names are never guessed from a
//!    centroid's raw cosine score (that invented names like "书籍" for body
//!    shots): every sub-scene name is a label its photos really matched.
//! 5. Sticky persistence: reviewed or renamed scenes survive re-clustering
//!    verbatim, exactly like reviewed persons do.

use rusqlite::Connection;
use serde::Serialize;
use std::collections::HashMap;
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
    /// Display name shown in the scene grid. May be embellished: it is never
    /// fed to the text encoder.
    zh: &'static str,
    /// English visual prompt phrase used to build the label embedding.
    base: &'static str,
    /// Chinese visual prompt phrase used by the multilingual encoder; kept
    /// literal and visual, independent from the display name.
    prompt_zh: &'static str,
}

const fn label(
    key: &'static str,
    family: &'static str,
    zh: &'static str,
    base: &'static str,
    prompt_zh: &'static str,
) -> SceneLabelDef {
    SceneLabelDef {
        key,
        family,
        zh,
        base,
        prompt_zh,
    }
}

/// The scene taxonomy. Keys and display names must stay unique — a test
/// guards that — because the display name is what the scene grid shows and
/// what the persistence layer de-duplicates.
const SCENE_LABEL_DEFS: &[SceneLabelDef] = &[
    // ---- landscape · 自然风光 ----
    label("mountains", "landscape", "山脉", "mountains and a mountain range", "连绵的山脉和山峰"),
    label("beach", "landscape", "海滩", "a sandy beach with the sea", "有沙滩和大海的海边"),
    label("ocean", "landscape", "大海", "the ocean and ocean waves", "大海和翻滚的海浪"),
    label("forest", "landscape", "森林", "a forest with tall trees", "长满高大树木的森林"),
    label("flower_field", "landscape", "花田", "a field of blooming flowers", "开满鲜花的田野"),
    label("flowers", "landscape", "花卉", "close-up flowers and plants", "花卉和植物的特写"),
    label("sunset", "landscape", "日落日出", "a sunset or sunrise sky", "日落或日出的天空"),
    label("night_sky", "landscape", "星空", "a starry night sky", "繁星点点的夜空"),
    label("snow", "landscape", "雪景", "snow covered scenery", "白雪覆盖的景色"),
    label("lake", "landscape", "湖泊", "a calm lake", "平静的湖泊"),
    label("river", "landscape", "河流", "a river stream", "流淌的河流"),
    label("waterfall", "landscape", "瀑布", "a waterfall", "倾泻而下的瀑布"),
    label("desert", "landscape", "沙漠", "a desert with sand dunes", "有沙丘的沙漠"),
    label("autumn", "landscape", "秋景", "autumn trees with fallen leaves", "秋天落叶的树木"),
    label("blossom", "landscape", "樱花", "cherry blossoms in spring", "春天盛开的樱花树"),
    label("grassland", "landscape", "草原", "a wide grassy meadow", "广阔的青草地"),
    label("jungle", "landscape", "雨林", "a tropical jungle", "茂密的热带雨林"),
    label("cave", "landscape", "洞穴", "a cave", "洞穴内部的岩壁"),
    label("fog", "landscape", "云雾", "a misty foggy landscape", "雾气弥漫的风景"),
    label("rainbow", "landscape", "彩虹", "a rainbow over the landscape", "横跨风景的彩虹"),
    // ---- city · 城市建筑 ----
    label("city_street", "city", "城市街道", "a city street with buildings", "两侧有建筑的城市街道"),
    label("skyline", "city", "城市天际线", "a city skyline panorama", "城市高楼天际线全景"),
    label("night_city", "city", "城市夜景", "a city skyline at night with lights", "夜晚亮灯的城市天际线"),
    label("building", "city", "建筑", "a building or architecture", "一栋建筑物"),
    label("bridge", "city", "桥梁", "a bridge", "一座桥梁"),
    label("temple", "city", "寺庙", "a Chinese temple or pagoda", "中式寺庙或宝塔"),
    label("church", "city", "教堂", "a church or cathedral", "教堂建筑"),
    label("castle", "city", "城堡", "a castle or palace", "城堡或宫殿建筑"),
    label("tower", "city", "高塔", "a tower or skyscraper", "高塔或摩天大楼"),
    label("alley", "city", "小巷", "a narrow alley", "狭窄的小巷"),
    label("city_park", "city", "公园", "a city park with trees", "有树木和步道的城市公园"),
    label("plaza", "city", "广场", "a public square plaza", "开阔的公共广场"),
    label("neon_street", "city", "霓虹街景", "a street at night with neon lights", "夜晚亮着霓虹灯的街道"),
    label("public", "city", "公共场所", "a public place with people around", "有人的公共场所"),
    label("station", "city", "车站机场", "a train station or airport", "火车站或机场大厅"),
    label("countryside", "city", "乡村田园", "a countryside village or farm", "乡村农舍和田园"),
    label("fountain", "city", "喷泉", "a fountain in a plaza", "广场上的喷泉"),
    // ---- indoor · 室内空间 ----
    label("bedroom", "indoor", "卧室", "a bedroom", "卧室里的床和卧室布置"),
    label("living_room", "indoor", "客厅", "a living room", "客厅里的沙发和家具"),
    label("kitchen", "indoor", "厨房", "a kitchen", "厨房里的橱柜和灶台"),
    label("bathroom", "indoor", "浴室", "a bathroom with a bathtub", "有浴缸的浴室"),
    label("hotel_room", "indoor", "酒店房间", "a hotel bedroom", "酒店客房里的床"),
    label("office", "indoor", "办公室", "an office room", "办公室里的办公桌和电脑"),
    label("restaurant", "indoor", "餐厅", "a restaurant interior", "餐厅内部的餐桌"),
    label("cafe", "indoor", "咖啡馆", "a coffee shop interior", "咖啡馆内部的吧台"),
    label("mall", "indoor", "商场", "a shopping mall interior", "商场内部的店铺"),
    label("library", "indoor", "图书馆", "a library with books", "摆满书的图书馆书架"),
    label("gym", "indoor", "健身房", "a gym interior", "健身房里的健身器械"),
    label("classroom", "indoor", "教室", "a classroom", "教室里的课桌椅和黑板"),
    label("studio", "indoor", "摄影棚", "a photo studio with softbox lights", "有柔光箱和背景布的摄影棚"),
    label("bar", "indoor", "酒吧", "a bar with drinks", "酒吧吧台上的酒瓶和酒杯"),
    label("stairs", "indoor", "楼梯", "a staircase", "室内的楼梯台阶"),
    label("corridor", "indoor", "走廊", "a corridor hallway", "狭长的走廊过道"),
    label("greenhouse", "indoor", "温室花房", "a greenhouse conservatory", "玻璃温室里的植物"),
    label("pool_indoor", "indoor", "泳池", "a swimming pool", "室内的游泳池"),
    // ---- food · 美食饮品 ----
    label("food_table", "food", "一桌美食", "a table full of food dishes", "摆满菜肴的餐桌"),
    label("dish", "food", "料理", "a plated dish of food", "一盘摆盘精致的料理"),
    label("dessert", "food", "甜点", "a dessert cake", "一块甜点蛋糕"),
    label("coffee", "food", "咖啡", "a cup of coffee", "一杯咖啡"),
    label("tea", "food", "茶饮", "a cup of tea", "一杯茶"),
    label("drink", "food", "饮品酒水", "a glass of drink", "一杯饮品或酒"),
    label("fruit", "food", "水果", "fresh fruits", "新鲜的水果"),
    label("barbecue", "food", "烧烤", "barbecue grill", "烧烤架上的烤肉"),
    label("sushi", "food", "寿司", "sushi", "寿司"),
    label("breakfast", "food", "早餐", "a breakfast table", "摆着早餐的餐桌"),
    // ---- animal · 动物 ----
    label("cat", "animal", "猫", "a cat", "一只猫"),
    label("dog", "animal", "狗", "a dog", "一只狗"),
    label("pet", "animal", "宠物", "a pet animal", "一只宠物"),
    label("wildlife", "animal", "野生动物", "a wild animal", "一只野生动物"),
    label("bird", "animal", "鸟类", "a bird", "一只鸟"),
    label("fish", "animal", "鱼类", "a fish underwater", "水下的鱼"),
    label("horse", "animal", "马", "a horse", "一匹马"),
    label("insect", "animal", "昆虫", "an insect or butterfly", "一只昆虫或蝴蝶"),
    // ---- people · 人物人像 ----
    label("selfie", "people", "自拍", "a selfie photo", "对着镜头自拍的人"),
    label("group_photo", "people", "多人合影", "a group photo of several people", "几个人的合影"),
    label("couple", "people", "情侣", "a couple in love", "一对亲密的情侣"),
    label("baby", "people", "婴幼儿", "a baby or toddler", "一个婴幼儿"),
    label("wedding", "people", "婚礼", "a wedding ceremony", "婚礼现场"),
    label("family", "people", "家庭", "a family photo", "一家人的合影"),
    label("crowd", "people", "人群", "a crowd of people", "密集的人群"),
    label("street_snap", "people", "街头抓拍", "a candid street photo of people", "街头抓拍的人物"),
    label("child", "people", "儿童", "a child", "一个儿童"),
    label("man", "people", "男性人像", "a portrait of a man", "一名男性的肖像"),
    label("woman", "people", "女性人像", "a portrait of a woman", "一名女性的肖像"),
    label("elderly", "people", "老人", "an elderly person portrait", "一位老人的肖像"),
    label("makeup", "people", "妆面", "a close-up of makeup on a face", "女性脸部妆容的特写"),
    label("hairstyle", "people", "发型", "a hairstyle photo", "展示发型的照片"),
    label("smile", "people", "笑容", "a smiling face", "面带笑容的脸"),
    label("stage_person", "people", "舞台人物", "a person on stage", "舞台上的人"),
    label("sport_person", "people", "运动人像", "a person doing sports", "正在运动的人"),
    // ---- framing · 构图景别 ----
    label("portrait_closeup", "framing", "人像特写", "a close-up portrait of a person's face", "人物脸部的特写人像"),
    label("portrait_half", "framing", "半身人像", "a half body portrait of a person", "人物半身的人像"),
    label("portrait_full", "framing", "全身人像", "a full body portrait of a person", "人物全身的人像"),
    label("silhouette", "framing", "剪影", "a silhouette of a person", "人物的剪影"),
    label("back_view", "framing", "背影", "a photo of a person seen from behind", "从背后拍摄的人物背影"),
    label("mirror_selfie", "framing", "镜面自拍", "a mirror selfie", "对着镜子拍摄的自拍"),
    // ---- body · 身体特质 ----
    label("fair_skin", "body", "白皙肤色", "a woman with fair pale skin", "皮肤白皙的女性"),
    label("tan_skin", "body", "小麦肤色", "a woman with tanned skin", "小麦色皮肤的女性"),
    label("dark_skin", "body", "深色肌肤", "a woman with dark brown skin", "深棕色皮肤的女性"),
    label("slim_figure", "body", "纤细苗条", "a slim slender woman's figure", "身材纤细苗条的女性"),
    label("average_figure", "body", "匀称体态", "a woman with an average balanced figure", "身材匀称的女性"),
    label("curvy_figure", "body", "丰满曲线", "a woman with a curvy voluptuous figure", "曲线丰满的女性"),
    label("plump_figure", "body", "丰腴圆润", "a woman with a plump fuller figure", "体态丰腴圆润的女性"),
    label("athletic_figure", "body", "健美线条", "a woman with a toned athletic body", "肌肉线条健美的女性"),
    label("small_bust", "body", "小巧胸型", "a woman with small breasts", "胸部小巧的女性"),
    label("medium_bust", "body", "中等胸型", "a woman with medium breasts", "胸部中等大小的女性"),
    label("full_bust", "body", "丰满胸型", "a woman with large breasts", "胸部丰满的女性"),
    label("tall_stature", "body", "高挑身材", "a tall woman", "身材高挑的女性"),
    label("petite_stature", "body", "娇小玲珑", "a petite short woman", "身材娇小的女性"),
    label("long_legs", "body", "修长美腿", "a woman with long legs", "双腿修长的女性"),
    label("long_hair", "body", "长发", "a woman with long hair", "留着长发的女性"),
    label("short_hair", "body", "短发", "a woman with short hair", "留着短发的女性"),
    label("updo_hair", "body", "盘发束发", "a woman with her hair tied up in a bun", "把头发盘起的女性"),
    label("blonde_hair", "body", "金发", "a woman with blonde hair", "金发女性"),
    label("brunette_hair", "body", "棕发", "a woman with brown hair", "棕发女性"),
    label("black_hair", "body", "黑发", "a woman with black hair", "黑发女性"),
    label("red_hair", "body", "红发", "a woman with red hair", "红发女性"),
    label("intimate_closeup", "body", "私密特写", "a close-up of a woman's intimate area", "女性私密部位的特写"),
    label("hairless_smooth", "body", "光洁无毛", "a smooth hairless intimate area", "光滑无毛的私密部位特写"),
    label("trimmed_neat", "body", "修剪修饰", "a neatly trimmed intimate area", "修剪整齐的私密部位特写"),
    label("natural_bushy", "body", "自然浓密", "a natural untrimmed intimate area", "自然未修剪的私密部位特写"),
    label("wet_glossy", "body", "水润光泽", "a close-up of wet glistening skin with water drops", "皮肤上有水珠、湿润滑亮的女性身体特写"),
    label("breasts_closeup", "body", "胸部特写", "a close-up of a woman's breasts", "女性胸部的特写"),
    label("buttocks_closeup", "body", "臀部特写", "a close-up of a woman's buttocks", "女性臀部的特写"),
    label("waist_belly", "body", "腰腹线条", "a close-up of a woman's waist and belly", "女性腰腹线条的特写"),
    label("freckles", "body", "雀斑", "a woman with freckles on her skin", "皮肤上有雀斑的女性"),
    label("tan_lines", "body", "晒痕", "a woman with tan lines on her skin", "皮肤上有晒痕的女性"),
    label("oiled_skin", "body", "油亮肌肤", "a woman with oiled glistening skin", "皮肤涂抹油光发亮的女性"),
    label("big_ass", "body", "丰臀", "a woman with a large round buttocks", "臀部丰满圆润的女性"),
    label("big_areolas", "body", "大乳晕", "a woman with large areolas", "乳晕较大的女性"),
    label("tattooed", "body", "纹身图案", "a woman with tattoos on her body", "身上有纹身的女性"),
    label("glasses", "body", "眼镜", "a woman wearing glasses", "戴着眼镜的女性"),
    // ---- fashion · 时尚写真 ----
    label("glamour", "fashion", "写真佳人", "a glamour portrait photo of a woman", "女性的性感写真肖像"),
    label("boudoir", "fashion", "私房写真", "a woman in lingerie posing on a bed", "穿着内衣在床上的私房写真"),
    label("lingerie", "fashion", "内衣写真", "a woman wearing lingerie", "穿着内衣的女性"),
    label("bikini", "fashion", "泳装比基尼", "a woman in a bikini swimsuit", "穿着比基尼泳装的女性"),
    label("stockings", "fashion", "丝袜高跟", "a woman wearing stockings and high heels", "穿着丝袜和高跟鞋的女性"),
    label("cosplay", "fashion", "角色扮演", "a person wearing a cosplay costume", "穿着角色扮演服装的人"),
    label("uniform", "fashion", "制服职业", "a woman wearing a business suit or uniform", "穿着职业制服或西装的女性"),
    label("artistic_nude", "fashion", "人体艺术", "an artistic nude photograph of a naked woman", "艺术裸体摄影中的裸体女性"),
    label("fitness_body", "fashion", "健身身材", "a fit woman with a toned body in a gym", "健身房里的健美身材女性"),
    label("street_fashion", "fashion", "时尚街拍", "a woman in fashionable street style clothing", "街头的时尚穿搭女性"),
    label("studio_portrait", "fashion", "沙龙写真", "a portrait photo taken in a photo studio", "在摄影棚拍摄的人像写真"),
    label("editorial", "fashion", "时尚大片", "a fashion editorial photo of a woman", "时尚杂志风格的人像大片"),
    label("swimwear", "fashion", "泳衣", "a woman wearing swimwear", "穿着泳衣的女性"),
    label("evening_gown", "fashion", "礼服", "a woman in an evening gown", "穿着晚礼服的女性"),
    label("casual_wear", "fashion", "休闲穿搭", "a person wearing casual clothes", "日常休闲穿搭的人"),
    label("traditional", "fashion", "传统服饰", "a person wearing traditional clothing", "穿着传统服饰的人"),
    label("feet", "fashion", "足部特写", "a close-up photo of feet", "双脚的特写"),
    label("heels", "fashion", "高跟鞋", "a close-up photo of high heels", "高跟鞋的特写"),
    // ---- outfit · 穿搭服饰 ----
    label("panties", "outfit", "内裤", "a woman wearing panties", "穿着内裤的女性"),
    label("thong", "outfit", "丁字裤", "a woman wearing a thong", "穿着丁字裤的女性"),
    label("dress", "outfit", "连衣裙", "a woman wearing a dress", "穿着连衣裙的女性"),
    label("jeans", "outfit", "牛仔裤", "a woman wearing jeans", "穿着牛仔裤的女性"),
    label("shorts", "outfit", "短裤", "a woman wearing shorts", "穿着短裤的女性"),
    label("skirt", "outfit", "短裙", "a woman wearing a skirt", "穿着短裙的女性"),
    label("socks", "outfit", "短袜", "a woman wearing socks", "穿着短袜的女性"),
    label("pantyhose", "outfit", "连裤袜", "a woman wearing pantyhose", "穿着连裤袜的女性"),
    label("leggings", "outfit", "紧身裤", "a woman wearing leggings", "穿着紧身裤的女性"),
    label("yoga_pants", "outfit", "瑜伽裤", "a woman wearing yoga pants", "穿着瑜伽裤的女性"),
    label("latex", "outfit", "乳胶衣", "a woman wearing latex clothing", "穿着乳胶衣的女性"),
    label("leather", "outfit", "皮衣", "a woman wearing leather clothing", "穿着皮衣的女性"),
    label("nurse", "outfit", "护士装", "a woman in a nurse costume", "穿着护士装的女性"),
    label("boots", "outfit", "长靴", "a woman wearing boots", "穿着长靴的女性"),
    // ---- style · 影调风格 ----
    label("black_white", "style", "黑白照片", "a black and white photograph", "黑白影调的照片"),
    label("film", "style", "胶片照片", "a film photo with grain", "带颗粒感的胶片照片"),
    label("dark_mood", "style", "暗调照片", "a low key dark moody photo", "低光暗调的照片"),
    label("bright_airy", "style", "高调明亮", "a bright airy high key photo", "明亮通透的高调照片"),
    // ---- activity · 活动运动 ----
    label("party", "activity", "聚会庆祝", "a party or celebration", "聚会庆祝的场景"),
    label("sports", "activity", "运动健身", "sports and fitness", "运动健身的场景"),
    label("yoga", "activity", "瑜伽", "a yoga pose", "做瑜伽姿势的人"),
    label("swimming", "activity", "游泳", "a person swimming in water", "在水中游泳的人"),
    label("running", "activity", "跑步", "a person running", "正在跑步的人"),
    label("cycling", "activity", "骑行", "a person riding a bicycle", "骑自行车的人"),
    label("concert", "activity", "演唱会", "a concert stage with lights", "灯光闪烁的演唱会舞台"),
    label("fireworks", "activity", "节庆烟花", "fireworks at night", "夜晚绽放的烟花"),
    label("wedding_dress", "activity", "婚纱照", "a bride in a wedding dress", "穿着婚纱的新娘"),
    label("spa", "activity", "水疗按摩", "a spa massage scene", "水疗按摩的场景"),
    label("cooking", "activity", "烹饪", "cooking in the kitchen", "在厨房做饭的人"),
    label("reading", "activity", "阅读", "a person reading a book", "正在看书阅读的人"),
    label("bathtub", "activity", "泡浴", "a woman bathing in a bathtub", "在浴缸里泡澡的女性"),
    label("shower", "activity", "淋浴", "a woman standing under a shower", "站在花洒下淋浴的女性"),
    // ---- object · 物品静物 ----
    label("still_life", "object", "静物", "a still life photo of objects", "静物摆放的照片"),
    label("book", "object", "书籍", "a book", "一本书"),
    label("clothing", "object", "服饰物品", "clothing and accessories", "衣服和配饰"),
    label("jewelry", "object", "珠宝首饰", "jewelry and accessories", "珠宝首饰"),
    label("vase_flowers", "object", "瓶插花", "flowers in a vase", "花瓶里的插花"),
    label("candle", "object", "蜡烛", "a lit candle", "点燃的蜡烛"),
    label("toy", "object", "玩具", "a toy", "一个玩具"),
    label("phone", "object", "手机", "a smartphone", "一部智能手机"),
    label("interior_decor", "object", "家居装饰", "home decor items in a room", "房间里的家居装饰品"),
    label("mirror", "object", "镜子", "a mirror", "一面镜子"),
    // ---- screen · 屏幕文档 ----
    label("screenshot", "screen", "屏幕截图", "a screenshot of a computer or phone screen", "电脑或手机屏幕截图"),
    label("game_screenshot", "screen", "游戏画面", "a video game screenshot", "电子游戏画面截图"),
    label("meme", "screen", "表情包梗图", "an internet meme image", "网络表情包梗图"),
    label("document", "screen", "文档纸张", "a paper document or book page", "纸质文档或书页"),
    label("qr_code", "screen", "二维码", "a QR code", "一个二维码"),
    label("chart", "screen", "图表", "a chart or graph", "一张图表"),
    label("chat", "screen", "聊天记录", "a chat conversation screenshot", "聊天记录截图"),
    label("web_page", "screen", "网页", "a web page screenshot", "网页截图"),
    // ---- transport · 交通出行 ----
    label("car", "transport", "汽车", "a car", "一辆汽车"),
    label("car_interior", "transport", "车内", "a car interior", "汽车内部"),
    label("train", "transport", "火车", "a train", "一列火车"),
    label("airplane", "transport", "飞机", "an airplane", "一架飞机"),
    label("boat", "transport", "船", "a boat on the water", "水面上的船"),
    label("bicycle", "transport", "自行车", "a bicycle", "一辆自行车"),
    label("road", "transport", "公路", "a long empty road", "一条空旷的公路"),
    // ---- art · 艺术创作 ----
    label("painting", "art", "绘画", "a painting artwork", "一幅绘画作品"),
    label("sculpture", "art", "雕塑", "a sculpture", "一座雕塑"),
    label("graffiti", "art", "涂鸦", "graffiti street art", "街头涂鸦"),
    label("illustration", "art", "插画", "an illustration or drawing", "一幅插画或手绘图"),
    label("calligraphy", "art", "书法", "Chinese calligraphy", "中国书法"),
    label("tattoo", "art", "纹身", "a tattoo close-up", "纹身的特写"),
    label("neon", "art", "霓虹灯", "neon lights", "霓虹灯管"),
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
/// template.
///
/// The Chinese template is only added when the active text encoder is the
/// multilingual one: the bundled English CLIP tokenizer turns CJK text into
/// noise tokens, which would poison a quarter of every label vector.
fn label_prompts(definition: &SceneLabelDef, multilingual: bool) -> Vec<String> {
    let mut prompts = vec![
        format!("a photo of {}", definition.base),
        format!("a photograph of {}", definition.base),
        format!("a high quality photo of {}", definition.base),
    ];
    if multilingual {
        prompts.push(format!("一张照片，展示{}", definition.prompt_zh));
    }
    prompts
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
}

/// 4-way unrolled dot product. CLIP/SigLIP embeddings are 512–1152 dims and
/// this is the inner loop of both 190-label scoring and k-means; four
/// independent accumulators remove the sequential dependency chain so LLVM
/// emits SIMD FMA instead of a scalar multiply-add loop.
fn dot(left: &[f32], right: &[f32]) -> f32 {
    let n = left.len().min(right.len());
    let (a, b) = (&left[..n], &right[..n]);
    let mut acc0 = 0.0f32;
    let mut acc1 = 0.0f32;
    let mut acc2 = 0.0f32;
    let mut acc3 = 0.0f32;
    let (a_chunks, a_rest) = a.as_chunks::<4>();
    let (b_chunks, b_rest) = b.as_chunks::<4>();
    for (x, y) in a_chunks.iter().zip(b_chunks.iter()) {
        acc0 += x[0] * y[0];
        acc1 += x[1] * y[1];
        acc2 += x[2] * y[2];
        acc3 += x[3] * y[3];
    }
    let mut sum = (acc0 + acc1) + (acc2 + acc3);
    for (&x, &y) in a_rest.iter().zip(b_rest.iter()) {
        sum += x * y;
    }
    sum
}

fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        for v in vec.iter_mut() {
            *v /= norm;
        }
    }
}

/// Build the label matrix for `dim` with a text encoder (the bundled CLIP
/// engine for the standard tier, the SigLIP 2 pack for the enhanced tier).
/// `encode` returns one vector per prompt; each label vector is the mean of
/// its prompt-ensemble vectors.
/// Text encoder callback used to build the label matrix (bundled CLIP engine
/// or the SigLIP 2 pack; one vector per prompt).
type LabelEncoder<'a> = &'a mut dyn FnMut(&[String]) -> Result<Vec<Vec<f32>>, String>;

fn build_label_space(
    dim: usize,
    multilingual: bool,
    encode: LabelEncoder<'_>,
) -> Result<LabelSpace, String> {
    let mut vectors = Vec::with_capacity(label_count());
    for definition in SCENE_LABEL_DEFS {
        let prompts = label_prompts(definition, multilingual);
        let encoded = encode(&prompts)?;
        if encoded.len() != prompts.len() {
            return Err(format!(
                "scene label '{}': encoder returned {} vectors for {} prompts",
                definition.key,
                encoded.len(),
                prompts.len()
            ));
        }
        let mut sum = vec![0.0_f32; dim];
        let mut used = 0usize;
        for mut vector in encoded {
            if vector.len() != dim {
                continue;
            }
            l2_normalize(&mut vector);
            for (slot, value) in sum.iter_mut().zip(vector.iter()) {
                *slot += value;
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
    /// Whether the photo cleared its tier's acceptance rule and joins a scene.
    accepted: bool,
    /// Other labels that also clear the acceptance bar, strongest first.
    extras: Vec<usize>,
}

/// A photo joins a label only when that label stands out from the rest of the
/// photo's own score distribution by this many standard deviations. Using the
/// per-photo z-score keeps the decision independent of the encoder's absolute
/// cosine scale; photos whose scores are flat match nothing in the taxonomy
/// and stay unassigned instead of being forced into a wrong scene.
const SCENE_ACCEPT_Z: f32 = 2.5;

/// Acceptance bar for the SigLIP 2 enhanced tier. SigLIP 2's score
/// distribution over the 190 labels is flatter than CLIP's: on a real
/// library sample the primary label's z-score had p10 ≈ 1.96 / p50 ≈ 2.32,
/// so the CLIP bar (2.5) would only accept ~30% of the photos. z >= 2.0
/// accepts ~87%, matching the standard tier's coverage.
const SCENE_ACCEPT_Z_ENHANCED: f32 = 2.0;

/// Upper bound on how many scenes one photo may join: membership is a
/// semantic "also appears in", not every label that grazes the bar.
const SCENE_MAX_LABELS: usize = 3;

#[cfg(test)]
fn photo_label(vector: &[f32], space: &LabelSpace, accept_z: f32) -> PhotoLabel {
    photo_label_with_families(vector, space, accept_z, &[])
}

/// Like `photo_label`, but additionally reserves up to one secondary label per
/// descriptor family (`body`, `framing`, `style` for the enhanced tier).
/// Without those slots the photo's secondary labels are filled by genre
/// synonyms (人体艺术 / 私房写真 / 内衣写真) and an attribute like
/// "白皙肤色" or "修长美腿" never makes it into the label set that names
/// sub-scenes.
fn photo_label_with_families(
    vector: &[f32],
    space: &LabelSpace,
    accept_z: f32,
    descriptor_families: &[&str],
) -> PhotoLabel {
    let mut scores: Vec<f32> = Vec::with_capacity(space.len());
    let mut sum = 0.0_f32;
    let mut sum_sq = 0.0_f32;
    for label in &space.vectors {
        let score = dot(vector, label);
        scores.push(score);
        sum += score;
        sum_sq += score * score;
    }
    // Primary label: the strongest *bucketable* label. Descriptor families
    // (body / framing / style) describe attributes of a scene — they are only
    // ever secondary labels, never a scene bucket of their own.
    let bucketable = |index: usize| !descriptor_families.contains(&label_family(index));
    let mut best = 0usize;
    let mut best_score = f32::MIN;
    for (index, &score) in scores.iter().enumerate() {
        if bucketable(index) && score > best_score {
            best_score = score;
            best = index;
        }
    }
    if best_score == f32::MIN {
        // Degenerate test space where every label is a descriptor.
        best = argmax_score(&scores).0;
        best_score = argmax_score(&scores).1;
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
    let accepted = standout >= accept_z && std > f32::EPSILON;
    let mut extras: Vec<usize> = Vec::new();
    if accepted {
        let mut order: Vec<usize> = (0..scores.len())
            .filter(|&index| index != best && bucketable(index))
            .collect();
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
        for family in descriptor_families {
            let mut family_best: Option<usize> = None;
            for (index, score) in scores.iter().enumerate() {
                if index == best || extras.contains(&index) || label_family(index) != *family {
                    continue;
                }
                if (score - mean) / std < accept_z {
                    continue;
                }
                if family_best.is_none_or(|current| *score > scores[current]) {
                    family_best = Some(index);
                }
            }
            if let Some(index) = family_best {
                extras.push(index);
            }
        }
    }
    PhotoLabel {
        best,
        standout,
        accepted,
        extras,
    }
}

/// Strongest score and its index (used only by the degenerate-label fallback).
fn argmax_score(scores: &[f32]) -> (usize, f32) {
    let mut best = 0usize;
    let mut best_score = f32::MIN;
    for (index, &score) in scores.iter().enumerate() {
        if score > best_score {
            best_score = score;
            best = index;
        }
    }
    (best, best_score)
}

/// Score every photo against the label matrix (parallel over photo chunks).
fn classify_photos_with_families(
    vectors: &[SceneVector],
    space: &LabelSpace,
    accept_z: f32,
    descriptor_families: &[&str],
) -> Vec<PhotoLabel> {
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
        accepted: false,
        extras: Vec::new(),
    });
    std::thread::scope(|scope| {
        for (chunk_index, out) in scored.chunks_mut(chunk).enumerate() {
            let start = chunk_index * chunk;
            let part = &vectors[start..start + out.len()];
            scope.spawn(move || {
                for (slot, vector) in out.iter_mut().zip(part.iter()) {
                    *slot = photo_label_with_families(&vector.vec, space, accept_z, descriptor_families);
                }
            });
        }
    });
    scored
}

/// How a library's scenes are organised. Glamour/nude-heavy libraries are
/// detected from the label distribution: generic fashion/genre labels fire on
/// almost every photo there, so they cannot name useful scenes. Those
/// libraries use body traits as primary buckets and background (environment)
/// labels as the secondary split; every other library keeps the general
/// taxonomy buckets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SceneMode {
    General,
    Glamour,
}

/// Families whose labels describe the setting/background of a photo.
const SCENE_BACKGROUND_FAMILIES: &[&str] = &["landscape", "city", "indoor"];
/// Families that identify a glamour/portrait library when they win the top
/// label of most photos.
const SCENE_GLAMOUR_FAMILIES: &[&str] = &["fashion", "body"];
/// Share of sampled photos whose strongest label is a glamour/body label above
/// which the library switches to the glamour layout.
const SCENE_GLAMOUR_SHARE_PERCENT: usize = 50;
/// Consensus share for glamour sub-scenes; background labels spread over many
/// settings, so the general 15% bar would rarely be reached.
const SCENE_GLAMOUR_SUBDIVIDE_PERCENT: usize = 4;
/// Minimum members of a glamour background sub-scene.
const SCENE_GLAMOUR_MIN_SCENE: usize = 30;
/// Maximum background sub-scenes carved out of one body-trait bucket.
const SCENE_GLAMOUR_MAX_SUBSCENES: usize = 5;
/// Photos per visual cluster in glamour mode: large libraries get finer
/// clusters so each cluster covers one coherent shoot / setting.
const SCENE_VISUAL_PHOTOS_PER_CLUSTER: usize = 180;
/// Lower/upper bound on the number of visual clusters.
const SCENE_VISUAL_MIN_CLUSTERS: usize = 8;
const SCENE_VISUAL_MAX_CLUSTERS: usize = 600;
/// Spherical k-means refinement rounds.
const SCENE_VISUAL_ITERATIONS: usize = 8;
/// Visual clusters smaller than this are folded into their nearest neighbour.
const SCENE_VISUAL_MIN_CLUSTER: usize = 20;
/// Minimum library-relative z-score for a body/outfit trait to name a cluster.
const SCENE_VISUAL_BODY_Z: f32 = 0.8;
/// Specific outfit labels that can name a glamour cluster. Generic labels like
/// 写真佳人 / 人体艺术 describe the whole library rather than one cluster.
const SCENE_OUTFIT_KEYS: &[&str] = &[
    "lingerie",
    "bikini",
    "stockings",
    "uniform",
    "cosplay",
    "swimwear",
    "evening_gown",
    "street_fashion",
    "feet",
    "heels",
    "panties",
    "thong",
    "dress",
    "jeans",
    "shorts",
    "skirt",
    "socks",
    "pantyhose",
    "leggings",
    "yoga_pants",
    "latex",
    "leather",
    "nurse",
    "boots",
];

/// Per-label mean and standard deviation of cosine scores over a library
/// sample. Standardising a label against the library itself turns a raw score
/// into "how much more X is this cluster than the typical photo here", which
/// removes prompt biases like 小巧胸型 matching nearly every photo.
struct LibraryCalibration {
    means: Vec<f32>,
    stds: Vec<f32>,
}

fn calibrate_label_scores(vectors: &[SceneVector], space: &LabelSpace) -> LibraryCalibration {
    let labels = space.len();
    let mut means = vec![0.0_f32; labels];
    let mut stds = vec![1.0_f32; labels];
    if vectors.is_empty() || labels == 0 {
        return LibraryCalibration { means, stds };
    }
    const MAX_SAMPLES: usize = 4096;
    let step = (vectors.len() / MAX_SAMPLES).max(1);
    let mut sums = vec![0.0_f32; labels];
    let mut sums_sq = vec![0.0_f32; labels];
    let mut sampled = 0usize;
    for vector in vectors.iter().step_by(step) {
        sampled += 1;
        for (index, label) in space.vectors.iter().enumerate() {
            let score = dot(&vector.vec, label);
            sums[index] += score;
            sums_sq[index] += score * score;
        }
    }
    let count = sampled.max(1) as f32;
    for index in 0..labels {
        let mean = sums[index] / count;
        let variance = (sums_sq[index] / count - mean * mean).max(0.0);
        means[index] = mean;
        stds[index] = variance.sqrt().max(1e-6);
    }
    LibraryCalibration { means, stds }
}

/// Detect whether this library is dominated by glamour/nude photos: the top
/// label of most sampled photos belongs to the fashion/body families.
fn detect_scene_mode(
    vectors: &[SceneVector],
    space: &LabelSpace,
    accept_z: f32,
) -> (SceneMode, usize) {
    if vectors.is_empty() || space.len() == 0 {
        return (SceneMode::General, 0);
    }
    const MAX_SAMPLES: usize = 1024;
    let step = (vectors.len() / MAX_SAMPLES).max(1);
    let mut sampled = 0usize;
    let mut glamour = 0usize;
    for vector in vectors.iter().step_by(step) {
        sampled += 1;
        let mut scores = Vec::with_capacity(space.len());
        let mut sum = 0.0_f32;
        let mut sum_sq = 0.0_f32;
        for label in &space.vectors {
            let score = dot(&vector.vec, label);
            scores.push(score);
            sum += score;
            sum_sq += score * score;
        }
        let count = space.len() as f32;
        let mean = sum / count;
        let variance = (sum_sq / count - mean * mean).max(0.0);
        let std = variance.sqrt();
        if std <= f32::EPSILON {
            continue;
        }
        let (best, best_score) = argmax_score(&scores);
        let standout = (best_score - mean) / std;
        if standout >= accept_z && SCENE_GLAMOUR_FAMILIES.contains(&label_family(best)) {
            glamour += 1;
        }
    }
    if sampled == 0 {
        return (SceneMode::General, 0);
    }
    let share = glamour * 100 / sampled;
    let mode = if glamour * 100 >= sampled * SCENE_GLAMOUR_SHARE_PERCENT {
        SceneMode::Glamour
    } else {
        SceneMode::General
    };
    (mode, share)
}

/// Number of visual clusters for a library of `photos` photos.
fn visual_cluster_count(photos: usize) -> usize {
    (photos / SCENE_VISUAL_PHOTOS_PER_CLUSTER)
        .clamp(SCENE_VISUAL_MIN_CLUSTERS, SCENE_VISUAL_MAX_CLUSTERS)
        .clamp(1, photos.max(1))
}

/// Deterministic spherical k-means over the photo embeddings.
///
/// Initial centres are chosen farthest-first from a deterministic subsample so
/// the result does not depend on random seeds; assignment runs in parallel
/// chunks. Tiny clusters are folded into their nearest remaining neighbour and
/// the returned indices are compacted to `0..clusters`.
fn visual_kmeans(group: &[SceneVector], k: usize) -> Vec<usize> {
    let n = group.len();
    let dim = group.first().map_or(0, |vector| vector.vec.len());
    let k = k.clamp(1, n.max(1));
    let sample_step = (n / 8192).max(1);
    let sample: Vec<usize> = (0..n).step_by(sample_step).collect();
    let k = k.min(sample.len());
    let mut centers: Vec<Vec<f32>> = Vec::with_capacity(k);
    centers.push(group[sample[0]].vec.clone());
    let mut nearest: Vec<f32> = sample
        .iter()
        .map(|&photo| dot(&group[photo].vec, &centers[0]))
        .collect();
    for _ in 1..k {
        let mut farthest = 0usize;
        let mut farthest_sim = f32::MAX;
        for (position, &sim) in nearest.iter().enumerate() {
            if sim < farthest_sim {
                farthest_sim = sim;
                farthest = position;
            }
        }
        let center = group[sample[farthest]].vec.clone();
        for (position, &photo) in sample.iter().enumerate() {
            let sim = dot(&group[photo].vec, &center);
            if sim > nearest[position] {
                nearest[position] = sim;
            }
        }
        centers.push(center);
    }
    let mut assignments = vec![0usize; n];
    for _ in 0..SCENE_VISUAL_ITERATIONS {
        let workers = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(4)
            .clamp(1, 8)
            .min(n.max(1));
        let chunk = n.div_ceil(workers);
        std::thread::scope(|scope| {
            for (chunk_index, out) in assignments.chunks_mut(chunk).enumerate() {
                let start = chunk_index * chunk;
                let part = &group[start..start + out.len()];
                let centers = &centers;
                scope.spawn(move || {
                    for (slot, vector) in out.iter_mut().zip(part.iter()) {
                        let mut best = 0usize;
                        let mut best_score = f32::MIN;
                        for (center_index, center) in centers.iter().enumerate() {
                            let score = dot(&vector.vec, center);
                            if score > best_score {
                                best_score = score;
                                best = center_index;
                            }
                        }
                        *slot = best;
                    }
                });
            }
        });
        let mut sums = vec![vec![0.0_f32; dim]; k];
        let mut counts = vec![0usize; k];
        for (photo, &cluster) in assignments.iter().enumerate() {
            counts[cluster] += 1;
            for (slot, value) in sums[cluster].iter_mut().zip(group[photo].vec.iter()) {
                *slot += value;
            }
        }
        for (cluster, sum) in sums.iter_mut().enumerate() {
            if counts[cluster] > 0 {
                l2_normalize(sum);
                centers[cluster] = sum.clone();
            } else {
                let fallback = sample[(cluster * 7919) % sample.len()];
                centers[cluster] = group[fallback].vec.clone();
            }
        }
    }
    let mut counts = vec![0usize; k];
    for &cluster in &assignments {
        counts[cluster] += 1;
    }
    let mut active = vec![true; k];
    let mut order: Vec<usize> = (0..k).filter(|&cluster| counts[cluster] > 0).collect();
    order.sort_by_key(|&cluster| counts[cluster]);
    for &cluster in &order {
        if !active[cluster] || counts[cluster] >= SCENE_VISUAL_MIN_CLUSTER {
            continue;
        }
        let mut best: Option<usize> = None;
        let mut best_score = f32::MIN;
        for other in 0..k {
            if other == cluster || !active[other] || counts[other] == 0 {
                continue;
            }
            let score = dot(&centers[cluster], &centers[other]);
            if score > best_score {
                best_score = score;
                best = Some(other);
            }
        }
        if let Some(target) = best {
            for assignment in &mut assignments {
                if *assignment == cluster {
                    *assignment = target;
                }
            }
            counts[target] += counts[cluster];
            counts[cluster] = 0;
            active[cluster] = false;
        }
    }
    let mut remap = vec![usize::MAX; k];
    let mut next_cluster = 0usize;
    for cluster in 0..k {
        if active[cluster] && counts[cluster] > 0 {
            remap[cluster] = next_cluster;
            next_cluster += 1;
        }
    }
    for assignment in &mut assignments {
        *assignment = remap[*assignment];
    }
    assignments
}

/// Fold near-synonym background labels so one setting does not split into two
/// near-identical scene names (hotel room vs bedroom, jungle vs forest,
/// ocean vs beach).
fn folded_background_index(index: usize) -> usize {
    let folded = match label_key(index) {
        "hotel_room" => "bedroom",
        "jungle" => "forest",
        "ocean" => "beach",
        _ => return index,
    };
    SCENE_LABEL_DEFS
        .iter()
        .position(|definition| definition.key == folded)
        .unwrap_or(index)
}

/// Visual-first glamour clustering.
///
/// Per-photo zero-shot label argmax is noisy: photos from the same shoot end
/// up under different body traits and backgrounds. The image embeddings, on
/// the other hand, separate actual shoots cleanly. We therefore group photos
/// by visual similarity first (spherical k-means), then name each coherent
/// cluster from its centroid: a body trait that stands out against the library
/// (z-score) plus the strongest background setting (raw cosine). Clusters that
/// receive the same name are merged into one scene.
fn cluster_visual_glamour(
    group: &[SceneVector],
    space: &LabelSpace,
    calibration: &LibraryCalibration,
) -> Vec<MachineCluster> {
    if group.is_empty() || space.len() == 0 {
        return Vec::new();
    }
    let k = visual_cluster_count(group.len());
    let assignments = visual_kmeans(group, k);
    let clusters = assignments
        .iter()
        .copied()
        .max()
        .map_or(0, |value| value + 1);
    let dim = group[0].vec.len();
    let mut sums = vec![vec![0.0_f32; dim]; clusters];
    let mut counts = vec![0usize; clusters];
    for (photo, &cluster) in assignments.iter().enumerate() {
        counts[cluster] += 1;
        for (slot, value) in sums[cluster].iter_mut().zip(group[photo].vec.iter()) {
            *slot += value;
        }
    }
    let body_indices: Vec<usize> = (0..space.len())
        .filter(|&index| {
            label_family(index) == "body"
                || label_family(index) == "outfit"
                || SCENE_OUTFIT_KEYS.contains(&label_key(index))
        })
        .collect();
    let background_indices: Vec<usize> = (0..space.len())
        .filter(|&index| SCENE_BACKGROUND_FAMILIES.contains(&label_family(index)))
        .collect();
    let mut merged: Vec<(String, String, f32, Vec<i64>)> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for cluster in 0..clusters {
        if counts[cluster] == 0 {
            continue;
        }
        l2_normalize(&mut sums[cluster]);
        let centroid = &sums[cluster];
        let scores: Vec<f32> = space
            .vectors
            .iter()
            .map(|label| dot(centroid, label))
            .collect();
        let best_body = body_indices.iter().copied().max_by(|&left, &right| {
            let z_left = (scores[left] - calibration.means[left]) / calibration.stds[left];
            let z_right = (scores[right] - calibration.means[right]) / calibration.stds[right];
            z_left.total_cmp(&z_right)
        });
        let body = best_body.filter(|&index| {
            (scores[index] - calibration.means[index]) / calibration.stds[index]
                >= SCENE_VISUAL_BODY_Z
        });
        let background = background_indices
            .iter()
            .copied()
            .filter(|&index| scores[index] > 0.0)
            .max_by(|&left, &right| scores[left].total_cmp(&scores[right]))
            .map(folded_background_index);
        let (name, key, score) = match (body, background) {
            (Some(body), Some(background)) => (
                format!("{} · {}", label_zh(body), label_zh(background)),
                label_key(body).to_string(),
                scores[body],
            ),
            (Some(body), None) => (
                label_zh(body).to_string(),
                label_key(body).to_string(),
                scores[body],
            ),
            (None, Some(background)) => (
                label_zh(background).to_string(),
                label_key(background).to_string(),
                scores[background],
            ),
            (None, None) => continue,
        };
        let members: Vec<i64> = assignments
            .iter()
            .enumerate()
            .filter(|(_, assigned)| **assigned == cluster)
            .map(|(photo, _)| group[photo].file_id)
            .collect();
        if let Some(&position) = by_name.get(&name) {
            merged[position].3.extend(members);
            if score > merged[position].2 {
                merged[position].2 = score;
            }
        } else {
            by_name.insert(name.clone(), merged.len());
            merged.push((name, key, score, members));
        }
    }
    merged.sort_by(|left, right| {
        right
            .3
            .len()
            .cmp(&left.3.len())
            .then(left.0.cmp(&right.0))
    });
    merged
        .into_iter()
        .map(|(name, key, score, members)| MachineCluster {
            primary_members: members.clone(),
            members,
            name: Some(name),
            label_key: Some(key),
            label_score: Some(score),
        })
        .collect()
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
// Bucket subdivision (naming v2)
// ---------------------------------------------------------------------------

/// A label bucket larger than this is subdivided into named sub-scenes. The
/// budget scales with the library (about one sixtieth of the photos) and is
/// clamped so tiny libraries keep whole buckets.
fn scene_size_budget(total: usize) -> usize {
    (total / 60).clamp(600, 2500)
}

/// Minimum percentage of a bucket's photos that must carry a secondary label
/// before that label becomes a sub-scene of its own. Below this share the
/// label is not a property of the bucket — naming a sub-scene after it would
/// be a guess.
const SCENE_SUBDIVIDE_PERCENT: usize = 15;

/// A scene inside one label bucket: the cluster row plus the secondary label
/// that defines it (`None` is the bucket's base scene, named after its label).
struct BucketScene {
    cluster: MachineCluster,
    qualifier: Option<usize>,
}

/// Unnormalized mean of the member vectors (used to score a candidate label
/// against the scene's centroid).
fn mean_vector(members: &[usize], vectors: &[SceneVector], dim: usize) -> Vec<f32> {
    let mut sum = vec![0.0_f32; dim];
    let mut count = 0usize;
    for &member in members {
        if let Some(vector) = vectors.get(member) {
            for (slot, value) in sum.iter_mut().zip(vector.vec.iter()) {
                *slot += value;
            }
            count += 1;
        }
    }
    if count > 0 {
        for slot in &mut sum {
            *slot /= count as f32;
        }
    }
    sum
}

/// One label bucket -> one scene or several semantically named scenes.
///
/// A bucket within the size budget is one scene named after its label. A
/// larger bucket is subdivided by consensus of the members' own *secondary*
/// labels (the labels that also cleared the acceptance bar for each photo): a
/// secondary label carried by at least `SCENE_SUBDIVIDE_SHARE` of the bucket's
/// photos becomes a sub-scene `"主标签 · 次标签"`. Every photo in such a
/// sub-scene really matched both labels, so the name cannot invent a property
/// the photos do not have. Photos whose secondary labels stay below the share
/// collect in the bucket's base scene named after the bucket label alone.
fn subdivide_bucket(
    bucket: usize,
    members: &[usize],
    scored: &[PhotoLabel],
    vectors: &[SceneVector],
    space: &LabelSpace,
    budget: usize,
    mode: SceneMode,
) -> Vec<BucketScene> {
    let dim = vectors.first().map_or(0, |vector| vector.vec.len());
    let scene_of = |qualifier: Option<usize>, group_members: &[usize]| -> BucketScene {
        let (label_index, name) = match qualifier {
            Some(qualifier) => (
                qualifier,
                format!("{} · {}", label_zh(bucket), label_zh(qualifier)),
            ),
            None => (bucket, label_zh(bucket).to_string()),
        };
        let mean = mean_vector(group_members, vectors, dim);
        let score = space
            .vectors
            .get(label_index)
            .map(|vector| dot(&mean, vector));
        let file_ids: Vec<i64> = group_members
            .iter()
            .filter_map(|&member| vectors.get(member).map(|vector| vector.file_id))
            .collect();
        BucketScene {
            cluster: MachineCluster {
                members: file_ids.clone(),
                primary_members: file_ids,
                name: Some(name),
                label_key: Some(label_key(label_index).to_string()),
                label_score: score,
            },
            qualifier,
        }
    };

    if mode == SceneMode::General && members.len() <= budget {
        return vec![scene_of(None, members)];
    }

    // How many of the bucket's photos carry each label as one of their own
    // accepted secondary labels.
    let mut counts = vec![0usize; space.len()];
    for &member in members {
        let Some(label) = scored.get(member) else {
            continue;
        };
        for &extra in &label.extras {
            if extra != bucket && extra < counts.len() {
                counts[extra] += 1;
            }
        }
    }
    let (percent, min_group) = match mode {
        SceneMode::General => (SCENE_SUBDIVIDE_PERCENT, 3usize),
        SceneMode::Glamour => (SCENE_GLAMOUR_SUBDIVIDE_PERCENT, SCENE_GLAMOUR_MIN_SCENE),
    };
    let threshold = members
        .len()
        .saturating_mul(percent)
        .div_ceil(100)
        .max(min_group);
    let mut qualifying: Vec<usize> = (0..space.len())
        .filter(|&label| label != bucket && counts[label] >= threshold)
        .collect();
    if qualifying.is_empty() {
        return vec![scene_of(None, members)];
    }
    // Largest consensus first, label index as the deterministic tie-break.
    // Cross-family qualifiers are preferred (a qualifier from another family
    // describes the bucket better than a near-synonym of its own family);
    // among equals the larger consensus wins, label index breaks ties.
    let cross_family = |label: usize| label_family(label) != label_family(bucket);
    qualifying.sort_by(|&left, &right| {
        (!cross_family(left))
            .cmp(&(!cross_family(right)))
            .then(counts[right].cmp(&counts[left]))
            .then(left.cmp(&right))
    });
    if mode == SceneMode::Glamour {
        qualifying.truncate(SCENE_GLAMOUR_MAX_SUBSCENES);
    }

    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut base: Vec<usize> = Vec::new();
    for &member in members {
        let chosen = scored.get(member).and_then(|label| {
            label
                .extras
                .iter()
                .copied()
                .find(|extra| qualifying.contains(extra))
        });
        match chosen {
            Some(qualifier) => groups.entry(qualifier).or_default().push(member),
            None => base.push(member),
        }
    }

    let mut scenes: Vec<BucketScene> = Vec::with_capacity(qualifying.len() + 1);
    for &qualifier in &qualifying {
        if let Some(group) = groups.remove(&qualifier) {
            if group.len() >= min_group {
                scenes.push(scene_of(Some(qualifier), &group));
            } else {
                base.extend(group);
            }
        }
    }
    let base_min = match mode {
        SceneMode::General => 3usize,
        SceneMode::Glamour => 1usize,
    };
    if base.len() >= base_min {
        scenes.push(scene_of(None, &base));
    }
    if scenes.is_empty() {
        return vec![scene_of(None, members)];
    }
    scenes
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
        // Only files that already have a thumbnail: without one the loop
        // would "process" them instantly as skips, which made the progress
        // counter race through thumb-less regions (that looked like 600k
        // files embedding in seconds) and then crawl once it reached the
        // fully-thumbnailed recent imports doing real per-image inference.
        // Thumb-less files are embedded later by the idle catalog sweep,
        // which decodes the original instead of the missing thumbnail.
        "SELECT a.id
         FROM afiles a
         JOIN afolders b ON b.id = a.folder_id
         WHERE a.embeds IS NULL
           AND EXISTS (SELECT 1 FROM athumbs t WHERE t.file_id = a.id)
           {}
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
    let batch = crate::t_ai_batch::batch_size();
    for (batch_index, chunk) in rows.chunks(batch).enumerate() {
        if is_cancelled() {
            break;
        }
        let mut images: Vec<Vec<u8>> = Vec::with_capacity(chunk.len());
        let mut ids: Vec<i64> = Vec::with_capacity(chunk.len());
        for &file_id in chunk {
            let thumb = crate::t_sqlite::AThumb::fetch(file_id)
                .ok()
                .flatten()
                .and_then(|thumb| thumb.thumb_data);
            if let Some(bytes) = thumb {
                images.push(bytes);
                ids.push(file_id);
            }
        }
        if !images.is_empty() {
            // One vision forward pass per batch, and one catalog transaction per
            // batch instead of one UPDATE per image. With a GPU provider this
            // keeps the device fed; on CPU it still removes the per-image run
            // overhead and cuts WAL churn on a 500k-photo backfill.
            let vectors = crate::t_ai_batch::encode_images_from_bytes_batch(app, &images);
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            let mut wrote = false;
            for (file_id, vector) in ids.iter().zip(vectors) {
                if let Ok(embedding) = vector {
                    let mut bytes = Vec::with_capacity(embedding.len() * 4);
                    for value in embedding {
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                    if tx
                        .execute(
                            "UPDATE afiles SET embeds = ?1 WHERE id = ?2",
                            rusqlite::params![bytes, file_id],
                        )
                        .is_ok()
                    {
                        produced += 1;
                        wrote = true;
                    }
                }
            }
            if wrote {
                tx.commit().map_err(|e| e.to_string())?;
            }
        }
        let done = ((batch_index + 1) * batch).min(total);
        if batch_index % 4 == 0 || done == total {
            emit_progress(app, "embedding", done, total);
        }
    }
    Ok(produced)
}

/// A parsed photo vector for clustering.
struct SceneVector {
    file_id: i64,
    vec: Vec<f32>,
}

/// Where the photo vectors come from (the two model tiers).
#[derive(Clone, Copy, PartialEq, Eq)]
enum SceneSource {
    /// Bundled CLIP ViT-B/32 in `afiles.embeds` (standard tier, CPU-friendly).
    Standard,
    /// Optional SigLIP 2 base pack in `file_embeddings` (enhanced tier).
    Enhanced,
}

/// Compute SigLIP 2 embeddings for every visible photo that lacks one.
/// Writes into `file_embeddings` under the pack's model key; a failing batch
/// is logged and skipped so one broken thumbnail never stops the run.
fn backfill_enhanced_embeddings(
    app: &tauri::AppHandle,
    conn: &Connection,
    engine: &mut crate::t_scene_pack::SceneEngine,
) -> Result<usize, String> {
    let sql = format!(
        // Thumbnail-only filter, same reasoning as the standard tier above.
        "SELECT a.id FROM afiles a JOIN afolders b ON b.id = a.folder_id
         WHERE NOT EXISTS (SELECT 1 FROM file_embeddings e WHERE e.model = ?1 AND e.file_id = a.id)
           AND EXISTS (SELECT 1 FROM athumbs t WHERE t.file_id = a.id)
           {}
         ORDER BY a.id ASC",
        visible_conditions()
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<i64> = stmt
        .query_map([crate::t_scene_pack::PACK_KEY], |row| row.get::<_, i64>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let total = rows.len();
    let mut produced = 0usize;
    let batch = crate::t_ai_batch::batch_size();
    for (batch_index, chunk) in rows.chunks(batch).enumerate() {
        if is_cancelled() {
            break;
        }
        let mut images: Vec<Vec<u8>> = Vec::new();
        let mut ids: Vec<i64> = Vec::new();
        for &file_id in chunk {
            let thumb = crate::t_sqlite::AThumb::fetch(file_id)
                .ok()
                .flatten()
                .and_then(|thumb| thumb.thumb_data);
            if let Some(bytes) = thumb {
                images.push(bytes);
                ids.push(file_id);
            }
        }
        if !images.is_empty() {
            match engine.encode_images(&images) {
                Ok(vectors) => {
                    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
                    for (file_id, vector) in ids.iter().zip(vectors.iter()) {
                        let mut bytes = Vec::with_capacity(vector.len() * 4);
                        for value in vector {
                            bytes.extend_from_slice(&value.to_le_bytes());
                        }
                        tx.execute(
                            "INSERT OR REPLACE INTO file_embeddings (model, file_id, embeds) VALUES (?1, ?2, ?3)",
                            rusqlite::params![crate::t_scene_pack::PACK_KEY, file_id, bytes],
                        )
                        .map_err(|e| e.to_string())?;
                        produced += 1;
                    }
                    tx.commit().map_err(|e| e.to_string())?;
                }
                Err(error) => {
                    crate::t_log::warn(
                        "scene",
                        &format!("enhanced embedding batch failed: {error}"),
                    );
                }
            }
        }
        let done = ((batch_index + 1) * batch).min(total);
        if batch_index % 4 == 0 || done >= total {
            emit_progress(app, "embedding", done, total);
        }
    }
    Ok(produced)
}

/// Load every visible photo that has an embedding, normalized, grouped by
/// embedding dimension (a mixed-dimension library clusters per dimension).
fn load_scene_vectors(
    conn: &Connection,
    source: SceneSource,
) -> Result<Vec<Vec<SceneVector>>, String> {
    let rows: Vec<(i64, Vec<u8>)> = match source {
        SceneSource::Standard => {
            let sql = format!(
                "SELECT a.id, a.embeds
                 FROM afiles a
                 JOIN afolders b ON b.id = a.folder_id
                 WHERE a.embeds IS NOT NULL {}
                 ORDER BY a.id ASC",
                visible_conditions()
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        }
        SceneSource::Enhanced => {
            let sql = format!(
                "SELECT a.id, e.embeds
                 FROM file_embeddings e
                 JOIN afiles a ON a.id = e.file_id
                 JOIN afolders b ON b.id = a.folder_id
                 WHERE e.model = ?1 {}
                 ORDER BY a.id ASC",
                visible_conditions()
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            stmt.query_map([crate::t_scene_pack::PACK_KEY], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
        }
    };

    let mut by_dim: HashMap<usize, Vec<SceneVector>> = HashMap::new();
    for (file_id, blob) in rows {
        if !blob.len().is_multiple_of(4) {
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
/// memberships. A bucket is one scene named after its label, unless it
/// outgrows the size budget: then it is subdivided by the consensus of its
/// members' own secondary labels (`subdivide_bucket`). Secondary-label
/// photos (their own label set contains this bucket's label) join the
/// matching sub-scene, or the bucket's base scene when nothing matches.
#[cfg(test)]
fn cluster_group(
    group: &[SceneVector],
    space: &LabelSpace,
    accept_z: f32,
) -> (Vec<MachineCluster>, usize, Vec<PhotoLabel>) {
    cluster_group_with_mode(group, space, accept_z, &[], SceneMode::General)
}

fn cluster_group_with_mode(
    group: &[SceneVector],
    space: &LabelSpace,
    accept_z: f32,
    descriptor_families: &[&str],
    mode: SceneMode,
) -> (Vec<MachineCluster>, usize, Vec<PhotoLabel>) {
    if mode == SceneMode::Glamour {
        let calibration = calibrate_label_scores(group, space);
        let clusters = cluster_visual_glamour(group, space, &calibration);
        return (clusters, 0, Vec::new());
    }
    let scored = classify_photos_with_families(group, space, accept_z, descriptor_families);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); space.len()];
    let mut secondary: Vec<Vec<usize>> = vec![Vec::new(); space.len()];
    let mut unlabeled = 0usize;
    for (photo, label) in scored.iter().enumerate() {
        if !label.accepted {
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
    let budget = scene_size_budget(group.len());
    let mut clusters: Vec<MachineCluster> = Vec::new();
    for (bucket, bucket_members) in buckets.iter_mut().enumerate() {
        if bucket_members.len() < 3 {
            continue;
        }
        let members = std::mem::take(bucket_members);
        let mut scenes = subdivide_bucket(bucket, &members, &scored, group, space, budget, mode);
        let base_index = scenes.iter().position(|scene| scene.qualifier.is_none());
        for &photo in &secondary[bucket] {
            let extras = &scored[photo].extras;
            let target = scenes
                .iter()
                .position(|scene| {
                    scene
                        .qualifier
                        .is_some_and(|qualifier| extras.contains(&qualifier))
                })
                .or(base_index);
            if let Some(target) = target {
                let file_id = group[photo].file_id;
                if !scenes[target].cluster.members.contains(&file_id) {
                    scenes[target].cluster.members.push(file_id);
                }
            }
        }
        clusters.extend(scenes.into_iter().map(|scene| scene.cluster));
    }
    (clusters, unlabeled, scored)
}

/// Full re-cluster run: backfill embeddings, classify photos into the label
/// taxonomy, subdivide big buckets by secondary-label consensus, persist the
/// scenes. The model tier comes from the `scene_model` setting:
///
/// * `standard` — bundled CLIP (CPU, no download);
/// * `enhanced` — SigLIP 2 base pack (GPU; the model must be installed);
/// * `auto` — enhanced when the pack is installed and a GPU is active,
///   standard otherwise.
pub fn recluster_scenes(
    app: &tauri::AppHandle,
    _threshold: Option<f32>,
    _auto_calibrate: Option<bool>,
) -> Result<(usize, usize), String> {
    SCENE_CANCEL.store(false, Ordering::SeqCst);
    let conn = crate::t_sqlite::open_conn()?;

    let preference = crate::t_config::get_scene_model();
    let pack_installed = crate::t_scene_pack::is_installed();
    let enhanced = match preference.as_str() {
        "standard" => false,
        "enhanced" => {
            if !pack_installed {
                return Err(
                    "the scene enhancement model pack (SigLIP 2 base) is not installed".to_string(),
                );
            }
            true
        }
        _ => pack_installed && crate::t_scene_pack::gpu_available_for_clustering(),
    };

    let groups: Vec<Vec<SceneVector>>;
    let space: Option<LabelSpace>;
    let descriptor_families: &[&str];
    if enhanced {
        emit_progress(app, "embedding", 0, 0);
        let mut engine = crate::t_scene_pack::SceneEngine::load()?;
        backfill_enhanced_embeddings(app, &conn, &mut engine)?;
        if is_cancelled() {
            return Ok((0, 0));
        }
        let dim = engine.dim();
        let label_space = {
            let mut encode = |texts: &[String]| engine.encode_texts(texts);
            build_label_space(dim, true, &mut encode)?
        };
        drop(engine);
        groups = load_scene_vectors(&conn, SceneSource::Enhanced)?;
        space = Some(label_space);
        descriptor_families = &["body", "framing", "style"];
    } else {
        emit_progress(app, "embedding", 0, 0);
        backfill_scene_embeddings(app, &conn)?;
        if is_cancelled() {
            return Ok((0, 0));
        }
        groups = load_scene_vectors(&conn, SceneSource::Standard)?;
        let dim = groups
            .iter()
            .find(|group| !group.is_empty())
            .map(|group| group[0].vec.len());
        space = match dim {
            Some(dim) => {
                let state = app.state::<crate::t_ai::AiState>();
                let mut engine = state
                    .0
                    .lock()
                    .map_err(|_| "AI engine lock poisoned".to_string())?;
                let multilingual =
                    engine.text_model_kind() == crate::t_ai::ImageSearchTextModel::Multilingual;
                let mut encode = |texts: &[String]| -> Result<Vec<Vec<f32>>, String> {
                    let mut vectors = Vec::with_capacity(texts.len());
                    for text in texts {
                        let (vector, norm) = engine.cached_text_vector(text)?;
                        let mut vec = vector.to_vec();
                        if norm > f32::EPSILON {
                            for value in &mut vec {
                                *value /= norm;
                            }
                        }
                        vectors.push(vec);
                    }
                    Ok(vectors)
                };
                Some(
                    build_label_space(dim, multilingual, &mut encode)
                        .map_err(|error| format!("Scene labels unavailable: {error}"))?,
                )
            }
            None => None,
        };
        descriptor_families = &[];
    }

    let accept_z = if enhanced {
        SCENE_ACCEPT_Z_ENHANCED
    } else {
        SCENE_ACCEPT_Z
    };
    let reviewed = snapshot_reviewed(&conn)?;
    let mut machine: Vec<MachineCluster> = Vec::new();
    if let Some(space) = &space {
        let dim = space.vectors.first().map_or(0, Vec::len);
        crate::t_log::info(
            "scene",
            &format!(
                "label taxonomy: {} labels, {} families, model={}",
                label_count(),
                SCENE_LABEL_DEFS
                    .iter()
                    .map(|definition| definition.family)
                    .collect::<std::collections::HashSet<_>>()
                    .len(),
                if enhanced { "siglip2_base" } else { "clip_b32" },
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
            let (mode, glamour_share) = detect_scene_mode(group, space, accept_z);
            crate::t_log::info(
                "scene",
                &format!(
                    "library mode: {} ({}% of sampled photos match fashion/body labels)",
                    match mode {
                        SceneMode::Glamour => "glamour (body traits primary, background features secondary)",
                        SceneMode::General => "general",
                    },
                    glamour_share
                ),
            );
            let (clusters, unlabeled, scored) =
                cluster_group_with_mode(group, space, accept_z, descriptor_families, mode);
            let mut standouts: Vec<f32> = scored.iter().map(|label| label.standout).collect();
            standouts.sort_by(|left, right| left.total_cmp(right));
            let multi_label = scored
                .iter()
                .filter(|label| label.accepted && !label.extras.is_empty())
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
    use std::collections::HashSet;

    #[test]
    fn unrolled_dot_matches_naive_dot() {
        for len in [0, 1, 3, 4, 7, 512, 1152] {
            let a: Vec<f32> = (0..len).map(|i| (i as f32 * 0.017).cos()).collect();
            let b: Vec<f32> = (0..len).map(|i| (i as f32 * 0.029).sin()).collect();
            let expected: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
            let actual = dot(&a, &b);
            assert!((actual - expected).abs() < 1e-3, "len={len}: {actual} vs {expected}");
        }
    }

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

    #[test]
    fn enhanced_vectors_load_from_the_embedding_table() {
        let conn = fixture();
        conn.execute_batch(
            "CREATE TABLE file_embeddings (model TEXT NOT NULL, file_id INTEGER NOT NULL, embeds BLOB NOT NULL, PRIMARY KEY (model, file_id));",
        )
        .unwrap();
        conn.execute("INSERT INTO afiles (id, folder_id) VALUES (1, 1)", [])
            .unwrap();
        let mut bytes = Vec::new();
        for value in [0.6_f32, 0.8_f32] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        conn.execute(
            "INSERT INTO file_embeddings (model, file_id, embeds) VALUES (?1, 1, ?2)",
            params![crate::t_scene_pack::PACK_KEY, bytes],
        )
        .unwrap();
        // The enhanced query must stay valid with the album visibility clause.
        let groups = load_scene_vectors(&conn, SceneSource::Enhanced).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 1);
        assert_eq!(groups[0][0].file_id, 1);
        assert!((groups[0][0].vec[0] - 0.6).abs() < 1e-5);
        assert!((groups[0][0].vec[1] - 0.8).abs() < 1e-5);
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
    fn prompt_ensemble_is_english_only_unless_multilingual() {
        let definition = &SCENE_LABEL_DEFS[0];
        // The bundled English CLIP tokenizer turns CJK text into noise, so the
        // Chinese template must stay out of its label vectors.
        let english = label_prompts(definition, false);
        assert_eq!(english.len(), 3);
        assert!(english[0].starts_with("a photo of "));
        assert!(english.iter().all(|prompt| !prompt.is_empty() && prompt.is_ascii()));
        // The multilingual encoder gets the Chinese template as well, built from
        // the visual prompt phrase rather than the display name.
        let multilingual = label_prompts(definition, true);
        assert_eq!(multilingual.len(), 4);
        assert!(multilingual[3].contains(definition.prompt_zh));
    }

    #[test]
    fn display_names_are_decoupled_from_visual_prompts() {
        // Display names may be embellished; the encoder must see the literal
        // visual description instead.
        let wet = &SCENE_LABEL_DEFS[label_index("wet_glossy")];
        assert_eq!(wet.zh, "水润光泽");
        assert!(wet.prompt_zh.contains("水珠"), "prompt_zh {}", wet.prompt_zh);
        assert_ne!(wet.zh, wet.prompt_zh);
        let bedroom = &SCENE_LABEL_DEFS[label_index("bedroom")];
        assert!(bedroom.prompt_zh.contains("床"), "prompt_zh {}", bedroom.prompt_zh);
        // Every label must keep a non-empty visual prompt in both languages,
        // and the Chinese prompt must use prompt_zh only.
        for definition in SCENE_LABEL_DEFS {
            assert!(!definition.prompt_zh.trim().is_empty(), "{}", definition.key);
            assert!(!definition.base.trim().is_empty(), "{}", definition.key);
            let prompts = label_prompts(definition, true);
            assert_eq!(
                prompts[3],
                format!("一张照片，展示{}", definition.prompt_zh),
                "{}",
                definition.key
            );
        }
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

    /// A descriptor label (body/framing/style) never becomes the primary
    /// bucket even when it has the highest raw score.
    #[test]
    fn descriptor_labels_never_become_primary_buckets() {
        let space = one_hot_space();
        let count = label_count();
        let cat = label_index("cat");
        let long_legs = label_index("long_legs");
        let mut vector = vec![0.0_f32; count];
        vector[cat] = 0.55;
        vector[long_legs] = 0.85;
        let plain = photo_label(&vector, &space, SCENE_ACCEPT_Z);
        assert_eq!(plain.best, long_legs, "without tier rules the strongest label wins");
        let enhanced = photo_label_with_families(&vector, &space, 2.0, &["body", "framing", "style"]);
        assert_eq!(enhanced.best, cat, "the bucketable label becomes the primary");
        assert!(
            enhanced.extras.contains(&long_legs),
            "the attribute still joins as a secondary label: {:?}",
            enhanced.extras
        );
    }

    /// The enhanced tier reserves one secondary slot per descriptor family
    /// (`body`, `framing`, `style`), so an attribute label like 修长美腿 still
    /// makes it into the photo's label set when two genre labels are stronger.
    #[test]
    fn descriptor_families_reserve_secondary_slots() {
        let space = one_hot_space();
        let count = label_count();
        let cat = label_index("cat");
        let beach = label_index("beach");
        let dog = label_index("dog");
        let long_legs = label_index("long_legs");
        assert_eq!(label_family(long_legs), "body");
        let mut vector = vec![0.0_f32; count];
        vector[cat] = 0.76;
        vector[beach] = 0.72;
        vector[dog] = 0.70;
        vector[long_legs] = 0.68;
        let plain = photo_label(&vector, &space, SCENE_ACCEPT_Z);
        assert_eq!(plain.best, cat);
        assert_eq!(plain.extras.len(), SCENE_MAX_LABELS - 1);
        assert!(!plain.extras.contains(&long_legs), "crowded out without slots");
        let with_body = photo_label_with_families(&vector, &space, SCENE_ACCEPT_Z, &["body"]);
        assert_eq!(with_body.best, cat);
        assert!(with_body.extras.contains(&long_legs), "body slot keeps 修长美腿: {:?}", with_body.extras);
        assert_eq!(with_body.extras.len(), SCENE_MAX_LABELS);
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

    /// An oversized bucket is subdivided by the consensus of the members' own
    /// secondary labels: a label carried by >= 15% of the bucket becomes a
    /// scene of its own named after both labels; below the share the bucket
    /// stays one scene, so no name is invented from weak evidence.
    #[test]
    fn oversized_buckets_subdivide_by_secondary_label_consensus() {
        let space = one_hot_space();
        let count = label_count();
        let cat = label_index("cat");
        let dog = label_index("dog");
        let black_white = label_index("black_white");
        let mut group = Vec::new();
        // cat bucket (700 photos): 200 also carry black-and-white (29%).
        for index in 0..200usize {
            let mut vec = vec![0.0_f32; count];
            vec[cat] = 0.7;
            vec[black_white] = 0.7;
            group.push(scene_vector(photo_id(index) + 1, vec));
        }
        for index in 0..500usize {
            let mut vec = vec![0.0_f32; count];
            vec[cat] = 0.9;
            group.push(scene_vector(photo_id(index) + 1001, vec));
        }
        // dog bucket (700 photos): only 50 carry black-and-white (7% < 15%).
        for index in 0..50usize {
            let mut vec = vec![0.0_f32; count];
            vec[dog] = 0.7;
            vec[black_white] = 0.7;
            group.push(scene_vector(photo_id(index) + 2001, vec));
        }
        for index in 0..650usize {
            let mut vec = vec![0.0_f32; count];
            vec[dog] = 0.9;
            group.push(scene_vector(photo_id(index) + 3001, vec));
        }
        let (clusters, unlabeled, _) = cluster_group(&group, &space, SCENE_ACCEPT_Z);
        assert_eq!(unlabeled, 0);
        let names: Vec<&str> = clusters.iter().filter_map(|c| c.name.as_deref()).collect();
        assert!(names.contains(&"猫"), "{names:?}");
        assert!(names.contains(&"猫 · 黑白照片"), "{names:?}");
        assert!(names.contains(&"狗"), "{names:?}");
        assert!(
            !names.iter().any(|name| name.starts_with("狗 ·")),
            "7% is below the share, so the dog bucket keeps its plain name: {names:?}"
        );
        let cat_sub = clusters
            .iter()
            .find(|cluster| cluster.name.as_deref() == Some("猫 · 黑白照片"))
            .unwrap();
        assert_eq!(cat_sub.members.len(), 200);
        assert_eq!(cat_sub.label_key.as_deref(), Some("black_white"));
        let cat_base = clusters
            .iter()
            .find(|cluster| cluster.name.as_deref() == Some("猫"))
            .unwrap();
        assert_eq!(cat_base.members.len(), 500);
        let dog_base = clusters
            .iter()
            .find(|cluster| cluster.name.as_deref() == Some("狗"))
            .unwrap();
        assert_eq!(dog_base.members.len(), 700);
    }

    /// A secondary-label photo joins the matching sub-scene of the other
    /// bucket when its own label set carries that qualifier, and the base
    /// scene otherwise.
    #[test]
    fn secondary_members_join_a_matching_subscene() {
        let space = one_hot_space();
        let count = label_count();
        let beach = label_index("beach");
        let car = label_index("car");
        let black_white = label_index("black_white");
        let mut group = Vec::new();
        // beach bucket (700 photos): 150 also carry black-and-white (21%).
        for index in 0..150usize {
            let mut vec = vec![0.0_f32; count];
            vec[beach] = 0.7;
            vec[black_white] = 0.7;
            group.push(scene_vector(photo_id(index) + 1, vec));
        }
        for index in 0..550usize {
            let mut vec = vec![0.0_f32; count];
            vec[beach] = 0.9;
            group.push(scene_vector(photo_id(index) + 1001, vec));
        }
        // 3 car photos whose own label set also contains beach and
        // black-and-white: they must land in the "海滩 · 黑白照片" sub-scene.
        for index in 0..3usize {
            let mut vec = vec![0.0_f32; count];
            vec[car] = 0.74;
            vec[beach] = 0.70;
            vec[black_white] = 0.70;
            group.push(scene_vector(photo_id(index) + 5001, vec));
        }
        let (clusters, unlabeled, _) = cluster_group(&group, &space, SCENE_ACCEPT_Z);
        assert_eq!(unlabeled, 0);
        let sub = clusters
            .iter()
            .find(|cluster| cluster.name.as_deref() == Some("海滩 · 黑白照片"))
            .unwrap();
        assert_eq!(sub.members.len(), 153, "150 primary + 3 secondary members");
        let base = clusters
            .iter()
            .find(|cluster| cluster.name.as_deref() == Some("海滩"))
            .unwrap();
        assert_eq!(base.members.len(), 550);
        let car_scene = clusters
            .iter()
            .find(|cluster| cluster.name.as_deref() == Some("汽车"))
            .unwrap();
        assert_eq!(car_scene.members.len(), 3);
        for index in 0..3usize {
            assert!(sub.members.contains(&(photo_id(index) + 5001)));
        }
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

    fn glamour_probe_vectors() -> (LabelSpace, Vec<SceneVector>) {
        let space = one_hot_space();
        let count = label_count();
        let long_legs = label_index("long_legs");
        let small_bust = label_index("small_bust");
        let full_bust = label_index("full_bust");
        let bathroom = label_index("bathroom");
        let beach = label_index("beach");
        let mut vectors = Vec::new();
        for index in 0..100usize {
            let mut vec = vec![0.0_f32; count];
            if index < 30 {
                vec[long_legs] = 0.9;
                vec[small_bust] = 0.1;
                vec[bathroom] = 0.6;
            } else if index < 60 {
                vec[full_bust] = 0.9;
                vec[long_legs] = 0.1;
                vec[beach] = 0.6;
            } else {
                vec[small_bust] = 0.9;
                vec[long_legs] = 0.1;
            }
            vectors.push(SceneVector {
                file_id: index as i64 + 1,
                vec,
            });
        }
        (space, vectors)
    }

    #[test]
    fn scene_mode_detects_glamour_and_general_libraries() {
        let space = one_hot_space();
        let count = label_count();
        let (_, glamour_vectors) = glamour_probe_vectors();
        let (mode, share) = detect_scene_mode(&glamour_vectors, &space, SCENE_ACCEPT_Z_ENHANCED);
        assert_eq!(mode, SceneMode::Glamour, "share {share}%");
        assert_eq!(share, 100);

        let cat = label_index("cat");
        let dog = label_index("dog");
        let general: Vec<SceneVector> = (0..24usize)
            .map(|index| {
                let mut vec = vec![0.0_f32; count];
                vec[if index % 2 == 0 { cat } else { dog }] = 0.9;
                SceneVector {
                    file_id: index as i64 + 1,
                    vec,
                }
            })
            .collect();
        let (mode, share) = detect_scene_mode(&general, &space, SCENE_ACCEPT_Z_ENHANCED);
        assert_eq!(mode, SceneMode::General, "share {share}%");
        assert_eq!(share, 0);
    }

    #[test]
    fn glamour_mode_uses_visual_clusters_named_by_body_and_background() {
        let (space, vectors) = glamour_probe_vectors();
        let (mode, _) = detect_scene_mode(&vectors, &space, SCENE_ACCEPT_Z_ENHANCED);
        assert_eq!(mode, SceneMode::Glamour);
        let (clusters, unlabeled, _) = cluster_group_with_mode(
            &vectors,
            &space,
            SCENE_ACCEPT_Z_ENHANCED,
            &["body", "framing", "style"],
            mode,
        );
        assert_eq!(unlabeled, 0);
        let by_name = |name: &str| {
            clusters
                .iter()
                .find(|cluster| cluster.name.as_deref() == Some(name))
                .unwrap_or_else(|| {
                    panic!(
                        "missing scene {name}: {:?}",
                        clusters.iter().map(|c| &c.name).collect::<Vec<_>>()
                    )
                })
        };
        let bathroom = by_name("修长美腿 · 浴室");
        assert_eq!(bathroom.members.len(), 30);
        assert_eq!(bathroom.label_key.as_deref(), Some("long_legs"));
        let beach = by_name("丰满胸型 · 海滩");
        assert_eq!(beach.members.len(), 30);
        let bust = by_name("小巧胸型");
        assert_eq!(bust.members.len(), 40);
        assert!(
            clusters
                .iter()
                .all(|cluster| cluster.name.as_deref() != Some("小巧胸型 · 浴室")),
            "background features must not leak into another body bucket"
        );
    }

}


/// Engineering probe for the scene-naming rework: prints, for the largest
/// scenes of a real library, which labels have the highest **excess**
/// (mean cosine inside the scene minus mean cosine over the whole library)
/// and where the label the old raw-cosine rule picked ranks. No assertions:
/// the numbers are ephemeral observations, never a baseline.
///
/// Run with the library closed (read-only open):
///   $env:LAP_SCENE_PROBE='1'; cargo test --lib naming_probe -- --ignored --nocapture
#[cfg(test)]
mod naming_probe {
    use super::*;
    use std::path::PathBuf;

    fn encode_text(
        tokenizer: &tokenizers::Tokenizer,
        session: &mut ort::session::Session,
        text: &str,
    ) -> Vec<f32> {
        let encoding = tokenizer.encode(text, true).expect("tokenize");
        let ids = encoding.get_ids();
        let mask = encoding.get_attention_mask();
        let ids_array = ndarray::Array::from_shape_vec(
            (1, ids.len()),
            ids.iter().map(|&x| i64::from(x)).collect(),
        )
        .unwrap();
        let mask_array = ndarray::Array::from_shape_vec(
            (1, mask.len()),
            mask.iter().map(|&x| i64::from(x)).collect(),
        )
        .unwrap();
        let ids_value = ort::value::Value::from_array(ids_array).unwrap();
        let mask_value = ort::value::Value::from_array(mask_array).unwrap();
        let uses_mask = session.inputs.iter().any(|input| input.name == "attention_mask");
        let outputs = if uses_mask {
            session
                .run(ort::inputs!["input_ids" => ids_value, "attention_mask" => mask_value])
                .unwrap()
        } else {
            session.run(ort::inputs!["input_ids" => ids_value]).unwrap()
        };
        if let Some(value) = outputs.get("pooler_output").or_else(|| outputs.get("text_embeds")) {
            let (_, data) = value.try_extract_tensor::<f32>().unwrap();
            return data.to_vec();
        }
        if let Some(value) = outputs.get("last_hidden_state") {
            let (shape, data) = value.try_extract_tensor::<f32>().unwrap();
            let hidden = usize::try_from(shape.last().copied().unwrap_or(512)).unwrap_or(512);
            return data[..hidden].to_vec();
        }
        let value = &outputs[0];
        let (shape, data) = value.try_extract_tensor::<f32>().unwrap();
        let hidden = usize::try_from(shape.last().copied().unwrap_or(512)).unwrap_or(512);
        data[..hidden].to_vec()
    }

    fn embedding_of(blob: &[u8], dim: usize) -> Option<Vec<f32>> {
        if blob.is_empty() || !blob.len().is_multiple_of(4) {
            return None;
        }
        let mut vector: Vec<f32> = blob
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        if vector.len() != dim {
            return None;
        }
        l2_normalize(&mut vector);
        Some(vector)
    }

    #[test]
    #[ignore = "engineering probe; needs LAP_SCENE_PROBE=1 and a local library"]
    fn scene_naming_excess_probe() {
        if std::env::var("LAP_SCENE_PROBE").as_deref() != Ok("1") {
            return;
        }
        let root = PathBuf::from(
            std::env::var("LAP_SCENE_PROBE_DIR").unwrap_or_else(|_| {
                format!(
                    r"{}\com.julyx10.lap",
                    std::env::var("LOCALAPPDATA").unwrap_or_default()
                )
            }),
        );
        let model_dir = root.join("models").join("multilingual");
        let tokenizer = tokenizers::Tokenizer::from_file(model_dir.join("tokenizer.json"))
            .expect("tokenizer");
        crate::t_ort::ensure().expect("ort");
        let mut session = ort::session::Session::builder()
            .unwrap()
            .with_intra_threads(6)
            .unwrap()
            .commit_from_file(model_dir.join("text_model.onnx"))
            .expect("text model");

        // Label matrix with the production prompt ensemble.
        let mut label_vectors: Vec<Vec<f32>> = Vec::with_capacity(SCENE_LABEL_DEFS.len());
        for definition in SCENE_LABEL_DEFS {
            let mut sum: Vec<f32> = Vec::new();
            for text in label_prompts(definition, true) {
                let mut vector = encode_text(&tokenizer, &mut session, &text);
                l2_normalize(&mut vector);
                if sum.is_empty() {
                    sum = vec![0.0; vector.len()];
                }
                if vector.len() == sum.len() {
                    for (slot, value) in sum.iter_mut().zip(vector.iter()) {
                        *slot += value;
                    }
                }
            }
            l2_normalize(&mut sum);
            label_vectors.push(sum);
        }
        let dim = label_vectors[0].len();
        eprintln!("labels: {} dim {}", label_vectors.len(), dim);

        let db_path = std::env::var("LAP_SCENE_PROBE_DB")
            .map(PathBuf::from)
            .unwrap_or_else(|_| root.join("libraries").join("default.db"));
        let conn = Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("db");
        conn.busy_timeout(std::time::Duration::from_secs(5)).ok();

        // Global mean embedding over a deterministic stride sample.
        let mut global_sum = vec![0.0_f32; dim];
        let mut global_count = 0usize;
        {
            let mut stmt = conn
                .prepare("SELECT embeds FROM afiles WHERE embeds IS NOT NULL")
                .unwrap();
            let mut rows = stmt.query([]).unwrap();
            let mut seen = 0usize;
            while let Some(row) = rows.next().unwrap() {
                seen += 1;
                if !seen.is_multiple_of(11) {
                    continue;
                }
                let blob: Vec<u8> = row.get(0).unwrap();
                if let Some(vector) = embedding_of(&blob, dim) {
                    for (slot, value) in global_sum.iter_mut().zip(vector.iter()) {
                        *slot += value;
                    }
                    global_count += 1;
                    if global_count >= 12_000 {
                        break;
                    }
                }
            }
        }
        let global_mean: Vec<f32> = global_sum
            .iter()
            .map(|value| value / global_count.max(1) as f32)
            .collect();
        let global_norm = global_mean.iter().map(|value| value * value).sum::<f32>().sqrt();
        eprintln!("global sample: {global_count} photos (mean vector norm {global_norm:.3})");

        let zh_to_index: std::collections::HashMap<&str, usize> = SCENE_LABEL_DEFS
            .iter()
            .enumerate()
            .map(|(index, definition)| (definition.zh, index))
            .collect();
        let key_to_index: std::collections::HashMap<&str, usize> = SCENE_LABEL_DEFS
            .iter()
            .enumerate()
            .map(|(index, definition)| (definition.key, index))
            .collect();

        let scenes: Vec<(i64, String, Option<String>, i64)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT s.id, s.name, s.label_key,
                            (SELECT COUNT(*) FROM scene_members m WHERE m.scene_id = s.id) AS c
                     FROM scenes s ORDER BY c DESC LIMIT 45",
                )
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
                .unwrap()
                .map(|row| row.unwrap())
                .collect()
        };
        struct SceneProbe {
            name: String,
            head: Option<usize>,
            label_key: Option<String>,
            size: i64,
            count: usize,
            leaf_mean: Vec<f32>,
        }
        let mut probes: Vec<SceneProbe> = Vec::new();
        for (scene_id, name, label_key, size) in scenes {
            let head_zh = name.split(" · ").next().unwrap_or(&name).to_string();
            let head = zh_to_index.get(head_zh.as_str()).copied();
            let mut sum = vec![0.0_f32; dim];
            let mut count = 0usize;
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT a.embeds FROM scene_members m JOIN afiles a ON a.id = m.file_id
                         WHERE m.scene_id = ?1 AND a.embeds IS NOT NULL LIMIT 1500",
                    )
                    .unwrap();
                let mut rows = stmt.query([scene_id]).unwrap();
                while let Some(row) = rows.next().unwrap() {
                    let blob: Vec<u8> = row.get(0).unwrap();
                    if let Some(vector) = embedding_of(&blob, dim) {
                        for (slot, value) in sum.iter_mut().zip(vector.iter()) {
                            *slot += value;
                        }
                        count += 1;
                    }
                }
            }
            if count == 0 {
                continue;
            }
            let leaf_mean: Vec<f32> = sum.iter().map(|value| value / count as f32).collect();
            probes.push(SceneProbe {
                name,
                head,
                label_key,
                size,
                count,
                leaf_mean,
            });
        }

        // Bucket mean = sample-count weighted mean of the leaves' means.
        let mut bucket_sums: HashMap<String, (Vec<f32>, usize)> = HashMap::new();
        for probe in &probes {
            let bucket = probe.name.split(" · ").next().unwrap_or(&probe.name).to_string();
            let entry = bucket_sums
                .entry(bucket)
                .or_insert_with(|| (vec![0.0_f32; dim], 0usize));
            for (slot, value) in entry.0.iter_mut().zip(probe.leaf_mean.iter()) {
                *slot += value * probe.count as f32;
            }
            entry.1 += probe.count;
        }

        for probe in &probes {
            let head_family = probe.head.map(label_family).unwrap_or("");
            let leaf_scores: Vec<f32> = label_vectors
                .iter()
                .map(|label| dot(&probe.leaf_mean, label))
                .collect();
            let bucket = probe.name.split(" · ").next().unwrap_or(&probe.name);
            let (bucket_sum, bucket_count) = bucket_sums
                .get(bucket)
                .map(|(sum, count)| (sum, *count))
                .unwrap_or((&probe.leaf_mean, 1));
            let bucket_mean: Vec<f32> = bucket_sum
                .iter()
                .map(|value| value / bucket_count.max(1) as f32)
                .collect();
            let bucket_scores: Vec<f32> = label_vectors
                .iter()
                .map(|label| dot(&bucket_mean, label))
                .collect();
            let delta: Vec<f32> = leaf_scores
                .iter()
                .zip(bucket_scores.iter())
                .map(|(leaf, bucket)| leaf - bucket)
                .collect();
            let mut order: Vec<usize> = (0..delta.len())
                .filter(|&index| Some(index) != probe.head && label_family(index) != head_family)
                .collect();
            order.sort_by(|&a, &b| delta[b].total_cmp(&delta[a]));
            let top: Vec<String> = order
                .iter()
                .take(6)
                .map(|&index| format!("{}:{:+.3}", label_zh(index), delta[index]))
                .collect();
            let current = probe
                .label_key
                .as_deref()
                .and_then(|key| key_to_index.get(key).copied())
                .map(|index| {
                    let rank = order
                        .iter()
                        .position(|&slot| slot == index)
                        .map_or(0, |position| i64::try_from(position + 1).unwrap_or(i64::MAX));
                    format!("{}:rank={} delta={:+.3}", label_zh(index), rank, delta[index])
                })
                .unwrap_or_else(|| "-".to_string());
            eprintln!(
                "{:5} {:20} cur[{current}] delta_top[{}]",
                probe.size,
                probe.name,
                top.join(" ")
            );
        }
    }
}
