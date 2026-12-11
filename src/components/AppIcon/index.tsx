import type { FC } from "react";
import { useState } from "react";
import AssetImage from "@/components/AssetImage";
import { cn } from "@/utils/cn";

interface AppIconProps {
  className?: string;
  src?: string | null;
}

/** 显示缓存的应用图标；文件缺失或无法加载时使用通用应用图标。 */
const AppIcon: FC<AppIconProps> = (props) => {
  const { className, src } = props;
  const [failedSrc, setFailedSrc] = useState<string | null>(null);

  const handleError = () => {
    setFailedSrc(src ?? null);
  };

  if (!src || src === failedSrc) {
    return (
      <i
        aria-hidden
        className={cn(
          "i-lucide:app-window size-4 shrink-0 text-ant-secondary",
          className,
        )}
      />
    );
  }

  return (
    <AssetImage
      alt=""
      aria-hidden
      className={cn("size-4 shrink-0 object-contain", className)}
      onError={handleError}
      src={src}
    />
  );
};

export default AppIcon;
