//! Lightweight T9 predictive word suggestions & Chinese Pinyin IME for the on-screen keyboard.
//! Supports selectable keyboard layouts (EN, RU, ZH).

use std::cell::RefCell;

thread_local! {
    static COMPOSING: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn reset() {
    COMPOSING.with(|c| c.borrow_mut().clear());
}

pub fn composing() -> String {
    COMPOSING.with(|c| c.borrow().clone())
}

pub fn push_char(ch: &str) {
    COMPOSING.with(|c| {
        let mut s = c.borrow_mut();
        if s.chars().count() < 24 {
            s.push_str(ch);
        }
    });
}

pub fn pop_char() {
    COMPOSING.with(|c| {
        c.borrow_mut().pop();
    });
}

/// Return up to 5 suggestions for the current composing prefix in the given layout ("en" | "ru" | "zh").
pub fn suggest(layout: &str) -> Vec<String> {
    let raw = composing();
    if raw.is_empty() {
        return Vec::new();
    }
    let q = raw.to_lowercase();
    match layout {
        "zh" => suggest_pinyin(&q),
        "ru" => suggest_words(&q, RU_WORDS),
        _ => suggest_words(&q, EN_WORDS),
    }
}

fn suggest_words(q: &str, dict: &[&str]) -> Vec<String> {
    let mut out = Vec::with_capacity(5);
    let cap = COMPOSING.with(|c| c.borrow().chars().next().map(|ch| ch.is_uppercase()).unwrap_or(false));
    for &w in dict {
        if w.starts_with(q) && w != q {
            let s = if cap {
                let mut chs = w.chars();
                match chs.next() {
                    Some(first) => first.to_uppercase().to_string() + chs.as_str(),
                    None => w.to_string(),
                }
            } else {
                w.to_string()
            };
            out.push(s);
            if out.len() >= 5 {
                break;
            }
        }
    }
    out
}

fn suggest_pinyin(q: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(6);
    // Exact match first (both multi-syllable words and single syllables)
    for &(py, hanzi) in PINYIN {
        if py == q {
            for cand in hanzi.split(' ') {
                if !cand.is_empty() && !out.iter().any(|x| x == cand) {
                    out.push(cand.to_string());
                    if out.len() >= 6 {
                        return out;
                    }
                }
            }
        }
    }
    // Prefix matches
    for &(py, hanzi) in PINYIN {
        if py.starts_with(q) && py != q {
            for cand in hanzi.split(' ') {
                if !cand.is_empty() && !out.iter().any(|x| x == cand) {
                    out.push(cand.to_string());
                    if out.len() >= 6 {
                        return out;
                    }
                }
            }
        }
    }
    out
}

const EN_WORDS: &[&str] = &[
    "the","be","to","of","and","in","that","have","it","for","not","on","with","he","as","you","do","at",
    "this","but","his","by","from","they","we","say","her","she","or","an","will","my","one","all","would",
    "there","their","what","so","up","out","if","about","who","get","which","go","me","when","make","can",
    "like","time","no","just","him","know","take","people","into","year","your","good","some","could","them",
    "see","other","than","then","now","look","only","come","its","over","think","also","back","after","use",
    "two","how","our","work","first","well","way","even","new","want","because","any","these","give","day",
    "most","us","hello","hi","thanks","thank","please","sorry","okay","yes","yeah","sure","great","nice",
    "awesome","good","morning","night","today","tomorrow","yesterday","please","help","need","want","love",
    "phone","settings","screen","camera","video","photo","music","radio","weather","calendar","clock","alarm",
    "notes","files","browser","internet","wifi","bluetooth","battery","volume","brightness","language","keyboard",
    "system","update","restart","power","search","open","close","save","delete","edit","copy","paste","send",
    "message","call","contact","email","friend","family","home","office","school","project","linux","android",
    "wayland","desktop","window","floating","screen","display","scale","rotate","minecraft","game","play","start",
    "stop","pause","resume","next","previous","back","forward","download","install","remove","check","done",
    "ready","loading","working","running","connected","disconnected","enabled","disabled","dark","light","theme",
    "wallpaper","widget","folder","dock","icon","label","notification","silent","vibrate","ring","airplane",
];

const RU_WORDS: &[&str] = &[
    "привет","пока","спасибо","пожалуйста","хорошо","ладно","отлично","супер","конечно","можно","нужно","надо",
    "сейчас","сегодня","завтра","вчера","утром","вечером","ночью","время","день","год","неделя","месяц",
    "человек","люди","друг","друзья","семья","дом","дома","работа","учёба","школа","город","улица","место",
    "телефон","экран","камера","фото","видео","музыка","радио","погода","календарь","часы","будильник",
    "заметки","файлы","браузер","интернет","вайфай","блютуз","батарея","зарядка","громкость","яркость",
    "язык","клавиатура","раскладка","настройки","система","обновление","перезагрузка","выключить","поиск",
    "открыть","закрыть","сохранить","удалить","изменить","копировать","вставить","отправить","сообщение",
    "звонок","позвонить","написать","посмотреть","сделать","сделай","работает","не","да","нет","как","что",
    "где","когда","почему","зачем","кто","это","этот","эта","эти","меня","тебя","тебе","мне","нам","вам",
    "очень","просто","быстро","плавно","красиво","удобно","нормально","понял","понятно","знаю","думаю",
    "хочу","могу","буду","будет","было","есть","только","тоже","ещё","уже","потом","сразу","всегда","никогда",
    "масштаб","поворот","окно","окна","приложение","приложения","игра","майнкрафт","режим","шторка","плитка",
    "тёмная","светлая","тема","обои","виджет","папка","значок","уведомления","звук","вибрация","память",
    "здравствуйте","доброе","утро","добрый","вечер","спокойной","ночи","извини","прости","помоги","проверь",
];

const PINYIN: &[(&str, &str)] = &[
    ("nihao", "你好 拟好"),
    ("xiexie", "谢谢"),
    ("zaijian", "再见"),
    ("zhongguo", "中国"),
    ("zhongwen", "中文"),
    ("shezhi", "设置"),
    ("shouji", "手机"),
    ("dianhua", "电话"),
    ("xinxi", "信息"),
    ("shijian", "时间"),
    ("tianqi", "天气"),
    ("yinyue", "音乐"),
    ("xiangji", "相机"),
    ("wenjian", "文件"),
    ("liulanqi", "浏览器"),
    ("jisuanqi", "计算器"),
    ("rili", "日历"),
    ("biji", "笔记"),
    ("shizhong", "时钟"),
    ("naozhong", "闹钟"),
    ("xitong", "系统"),
    ("yuyan", "语言"),
    ("jianpan", "键盘"),
    ("pingmu", "屏幕"),
    ("liangdu", "亮度"),
    ("yinliang", "音量"),
    ("dianchi", "电池"),
    ("wangluo", "网络"),
    ("lanya", "蓝牙"),
    ("tongzhi", "通知"),
    ("sousuo", "搜索"),
    ("yingyong", "应用"),
    ("chuangkou", "窗口"),
    ("zhuomian", "桌面"),
    ("xuanzhuan", "旋转"),
    ("suofang", "缩放"),
    ("guanji", "关机"),
    ("chongqi", "重启"),
    ("suoping", "锁屏"),
    ("ni", "你 泥 拟 逆"),
    ("wo", "我 握 卧 窝"),
    ("ta", "他 她 它 塔"),
    ("de", "的 得 地 德"),
    ("shi", "是 时 事 十 市 室"),
    ("bu", "不 步 部 补"),
    ("zai", "在 再 载"),
    ("you", "有 又 右 友 由"),
    ("he", "和 河 合 喝 核"),
    ("ren", "人 认 任 忍"),
    ("zhe", "这 着 者 折"),
    ("na", "那 拿 哪 纳"),
    ("zhong", "中 重 种 钟 终"),
    ("da", "大 打 达 答"),
    ("xiao", "小 笑 校 效"),
    ("hao", "好 号 豪 耗"),
    ("lai", "来 赖 莱"),
    ("qu", "去 区 取 趣"),
    ("kan", "看 砍 刊"),
    ("xiang", "想 像 向 响 香"),
    ("yao", "要 药 摇 远"),
    ("zuo", "做 作 坐 左 座"),
    ("shuo", "说 硕 烁"),
    ("men", "们 门 闷"),
    ("ge", "个 歌 哥 格 各"),
    ("yi", "一 以 已 意 义 医"),
    ("er", "二 儿 而 耳"),
    ("san", "三 散 伞"),
    ("si", "四 思 死 司 丝"),
    ("wu", "五 无 物 午 屋"),
    ("liu", "六 流 留 柳"),
    ("qi", "七 起 气 期 奇 器"),
    ("ba", "八 把 吧 爸 巴"),
    ("jiu", "九 就 久 旧 酒"),
    ("bai", "百 白 摆 败"),
    ("qian", "千 前 钱 浅 签"),
    ("wan", "万 完 晚 玩 碗"),
    ("tian", "天 田 甜 填"),
    ("nian", "年 念 粘"),
    ("yue", "月 越 约 乐"),
    ("ri", "日"),
    ("shang", "上 商 伤 尚"),
    ("xia", "下 夏 吓 厦"),
    ("li", "里 力 理 立 离 礼"),
    ("wai", "外 歪"),
    ("kai", "开 凯 楷"),
    ("guan", "关 管 观 官 馆"),
    ("xin", "新 心 信 辛 欣"),
    ("lao", "老 劳 牢"),
    ("gao", "高 告 搞 稿"),
    ("di", "低 地 第 底 弟"),
    ("kuai", "快 块 筷"),
    ("man", "慢 满 漫"),
    ("duo", "多 朵 躲 夺"),
    ("shao", "少 烧 稍 绍"),
    ("dui", "对 队 堆"),
    ("cuo", "错 措 搓"),
    ("hui", "会 回 灰 汇 惠"),
    ("ke", "可 课 客 科 刻"),
    ("neng", "能 农"),
    ("dao", "到 道 倒 导 刀"),
    ("wei", "为 位 未 味 微 维"),
    ("zi", "自 字 子 紫 资"),
    ("jia", "家 加 假 价 架"),
    ("xue", "学 雪 血 穴"),
    ("gong", "工 公 共 功 供"),
    ("dian", "电 点 店 典 垫"),
    ("hua", "话 花 画 化 划"),
    ("wang", "网 王 望 往 忘"),
    ("ming", "明 名 命 鸣"),
    ("ai", "爱 矮 哀 挨"),
    ("peng", "朋 碰 棚"),
    ("mei", "美 没 每 妹 煤"),
    ("hen", "很 恨 狠 痕"),
    ("dou", "都 豆 斗 读"),
    ("hai", "还 海 害 孩"),
    ("ye", "也 夜 业 叶 爷"),
    ("dan", "但 单 蛋 淡 担"),
    ("yin", "因 音 银 引 印"),
    ("suo", "所 锁 缩 索"),
    ("ru", "如 入 乳 儒"),
    ("guo", "国 果 过 锅"),
    ("sheng", "生 声 省 升 胜"),
    ("huo", "活 火 或 货 获"),
    ("dong", "东 动 冬 懂 洞"),
    ("xi", "西 喜 希 息 洗 细"),
    ("nan", "南 男 难"),
    ("bei", "北 被 背 杯 倍"),
    ("shui", "水 睡 谁 税"),
    ("chi", "吃 持 池 迟 尺"),
    ("he", "喝 和 合 河"),
    ("zou", "走 奏 骤"),
    ("pao", "跑 泡 炮 抛"),
    ("ting", "听 停 厅 庭 挺"),
    ("xie", "写 谢 些 鞋 协"),
    ("du", "读 度 独 都 毒"),
    ("wen", "问 文 温 闻 稳"),
    ("da", "答 大 打 达"),
    ("bang", "帮 棒 绑 旁"),
    ("qing", "请 清 轻 青 情 晴"),
    ("xie", "谢 写 些 鞋"),
    ("zhao", "找 照 招 着 早"),
    ("gei", "给"),
    ("rang", "让 壤 嚷"),
    ("ba", "把 吧 八 爸"),
    ("gen", "跟 根 更"),
    ("cong", "从 聪 匆 丛"),
    ("xiang", "向 想 像 响 香"),
    ("bi", "比 笔 必 闭 币"),
    ("geng", "更 耕 梗"),
    ("zui", "最 嘴 罪 醉"),
    ("feichang", "非常"),
    ("keyi", "可以"),
    ("meiyou", "没有"),
    ("shenme", "什么"),
    ("zenme", "怎么"),
    ("weishenme", "为什么"),
    ("xianzai", "现在"),
    ("jintian", "今天"),
    ("mingtian", "明天"),
    ("zuotian", "昨天"),
    ("duoshao", "多少"),
    ("zhidao", "知道"),
    ("xihuan", "喜欢"),
    ("gongzuo", "工作"),
    ("xuexi", "学习"),
    ("pengyou", "朋友"),
    ("jiaren", "家人"),
    ("wenti", "问题"),
    ("fangfa", "方法"),
    ("kaishi", "开始"),
    ("jieshu", "结束"),
    ("chenggong", "成功"),
    ("shibai", "失败"),
    ("jixu", "继续"),
    ("tingzhi", "停止"),
    ("fanhui", "返回"),
    ("queding", "确定"),
    ("quxiao", "取消"),
    ("baocun", "保存"),
    ("shanchu", "删除"),
    ("anzhuang", "安装"),
    ("xiezai", "卸载"),
    ("gengxin", "更新"),
    ("lianjie", "连接"),
    ("duankai", "断开"),
];
