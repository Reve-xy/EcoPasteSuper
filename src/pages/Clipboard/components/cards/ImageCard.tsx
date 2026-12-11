import type { CSSProperties, FC } from "react";
import { useSnapshot } from "valtio";
import AssetImage from "@/components/AssetImage";
import { settingsState } from "@/stores/settings";
import type { ClipboardItem } from "@/types/clipboard";

/**
 * 图片类卡片：按 `content`（文件名）向 Rust 取缩略图路径并 `convertFileSrc` 加载。
 * 高度按设置限制，宽高来自 DB（width/height），不存在时不展示尺寸文案。
 * OCR 文本保留在条目检索数据中，但不在图片缩略图下方展示。
 */
const ImageCard: FC<ClipboardItem> = (props) => {
  const { imageThumbnailPath } = props;
  const { clipboard } = useSnapshot(settingsState);
  const style: CSSProperties = {
    maxHeight: clipboard.display.imageMaxHeight,
  };

  return (
    <div className="flex flex-col gap-1">
      <AssetImage
        className="self-start"
        src={imageThumbnailPath}
        style={style}
      />
    </div>
  );
};

export default ImageCard;
