import { Spin } from "antd";
import { type FC, lazy, Suspense, useState } from "react";
import { useSnapshot } from "valtio";
import SelectionToolbar from "@/components/SelectionToolbar";
import { useClipboardWindowEditableFocus } from "@/hooks/useClipboardWindowEditableFocus";
import { settingsState } from "@/stores/settings";
import { cn } from "@/utils/cn";
import FilterChips from "./components/FilterChips";
import Footer from "./components/Footer";
import Group from "./components/Group";
import Header from "./components/Header";
import List from "./components/List";
import SideNav from "./components/SideNav";

const RecycleBinModal = lazy(() => {
  return import("../Preference/components/RecycleBinModal");
});

/**
 * 剪贴板主窗口，按设置在历史列表四周布置分组栏。
 */
const Clipboard: FC = () => {
  useClipboardWindowEditableFocus();

  const { clipboard } = useSnapshot(settingsState);
  const { layout } = clipboard.display;
  const isSideNav = layout === "sideNav" || layout === "right";
  const [recycleBinOpen, setRecycleBinOpen] = useState(false);

  const openRecycleBin = () => {
    setRecycleBinOpen(true);
  };

  const closeRecycleBin = () => {
    setRecycleBinOpen(false);
  };

  const recycleBin = recycleBinOpen ? (
    <Suspense fallback={<Spin fullscreen />}>
      <RecycleBinModal onCancel={closeRecycleBin} open />
    </Suspense>
  ) : null;

  return (
    <div
      className="flex size-screen flex-col overflow-hidden bg-ant-container"
      data-tauri-drag-region
    >
      <Header onOpenRecycleBin={openRecycleBin} />

      <FilterChips />

      <div
        className={cn("flex min-h-0 flex-1 overflow-hidden", {
          "flex-col": !isSideNav,
        })}
      >
        {layout === "classic" && <Group atBottom={false} />}
        {layout === "sideNav" && <SideNav side="left" />}

        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <List recycleBinOpen={recycleBinOpen} />
        </div>

        {layout === "right" && <SideNav side="right" />}
        {layout === "bottom" && <Group atBottom />}
      </div>

      <Footer />

      <SelectionToolbar />
      {recycleBin}
    </div>
  );
};

export default Clipboard;
