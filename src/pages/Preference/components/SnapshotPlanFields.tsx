import { Checkbox, Select } from "antd";
import type { FC } from "react";
import { useTranslation } from "react-i18next";
import { SYNC_CONTENT_OPTIONS } from "@/constants/clipboardTypeVisuals";
import type { SyncContentCategory } from "@/types/clipboard";
import type { SnapshotMode, SnapshotPlan } from "@/types/cloudSync";

const MODES: SnapshotMode[] = ["full", "lite", "categories", "favorites"];

interface SnapshotPlanFieldsProps {
  disabled?: boolean;
  onChange: (plan: SnapshotPlan) => void;
  value: SnapshotPlan;
}

/** Give immediate and scheduled snapshots the same exact categories and favorite filter. */
const SnapshotPlanFields: FC<SnapshotPlanFieldsProps> = (props) => {
  const { disabled, onChange, value } = props;
  const { t } = useTranslation(["preferences", "clipboard"]);
  const options = MODES.map((mode) => {
    return { label: t(`cloudTasks.mode.${mode}`), value: mode };
  });
  const categories = SYNC_CONTENT_OPTIONS.map((option) => {
    return { label: t(option.labelKey), value: option.value };
  });
  const changeMode = (mode: SnapshotMode) => {
    if (mode === "categories") {
      onChange({
        categories: categories.map((category) => {
          return category.value;
        }),
        favoritesOnly: false,
        mode,
      });
      return;
    }
    onChange({ mode });
  };
  const changeCategories = (selected: SyncContentCategory[]) => {
    if (value.mode === "categories")
      onChange({ ...value, categories: selected });
  };
  const changeFavorites = (event: { target: { checked: boolean } }) => {
    if (value.mode === "categories")
      onChange({ ...value, favoritesOnly: event.target.checked });
  };

  return (
    <div className="grid gap-2">
      <Select
        aria-label={t("cloudTasks.snapshotMode")}
        className="w-full"
        disabled={disabled}
        onChange={changeMode}
        options={options}
        popupMatchSelectWidth={false}
        value={value.mode}
      />
      <span className="text-ant-secondary text-xs">
        {t(`cloudTasks.modeHint.${value.mode}`)}
      </span>
      {value.mode === "categories" ? (
        <>
          <Checkbox.Group
            aria-label={t("syncScope.categories")}
            className="grid grid-cols-3 gap-2"
            disabled={disabled}
            onChange={changeCategories}
            options={categories}
            value={value.categories}
          />
          <Checkbox
            checked={value.favoritesOnly}
            disabled={disabled}
            onChange={changeFavorites}
          >
            {t("cloudSync.favorites")}
          </Checkbox>
        </>
      ) : null}
    </div>
  );
};

export default SnapshotPlanFields;
