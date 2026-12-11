# 从 pypinyin(MIT)导出「含多音字的词组 → 拼音」词典,供 Rust 侧分词正音用。
# 用法: python scripts/export_pinyin_dict.py <输出路径>
# 数据来源与许可: python-pinyin (https://github.com/mozillazg/python-pinyin), MIT License。
import sys

import pypinyin
from pypinyin import phrases_dict as pd
from pypinyin.pinyin_dict import pinyin_dict as single_dict

TONE_MAP = str.maketrans(
    "āáǎàēéěèīíǐìōóǒòūúǔùǖǘǚǜ",
    "aaaa" + "eeee" + "iiii" + "oooo" + "uuuu" + "vvvv",
)


def detone(s: str) -> str:
    return s.translate(TONE_MAP).replace("ü", "v")


def main() -> None:
    out_path = sys.argv[1]

    # 多音字集合:单字字典里读音带逗号的字。
    polyphone_codes = {
        code
        for code, readings in single_dict.items()
        if "," in readings
    }

    kept = 0
    skipped_mismatch = 0
    with open(out_path, "w", encoding="utf-8", newline="\n") as f:
        f.write("# 中文词组拼音词典(含多音字的词,来源 pypinyin MIT,由 scripts/export_pinyin_dict.py 导出)\n")
        f.write("# 格式: 每行「词 读音1 读音2 ...」,读音数与字数一致,已去声调、ü→v。\n")
        for word, readings in pd.phrases_dict.items():
            chars = [ord(c) for c in word]
            # 仅保留含多音字的词——单音字词不需要词典正音;长度限制对齐分词窗口。
            if 2 <= len(word) <= 8 and any(c in polyphone_codes for c in chars):
                if all(0x4E00 <= c <= 0x9FFF for c in chars):
                    # 词组值为每字一个读音列表(多音词组会给出多个候选),取第一读音。
                    plains = [
                        detone(r[0] if isinstance(r, (list, tuple)) else r)
                        for r in readings
                    ]
                    if len(plains) == len(word):
                        f.write(f"{word} {' '.join(plains)}\n")
                        kept += 1
                    else:
                        skipped_mismatch += 1

    print(f"kept={kept} skipped_mismatch={skipped_mismatch}")


if __name__ == "__main__":
    main()
