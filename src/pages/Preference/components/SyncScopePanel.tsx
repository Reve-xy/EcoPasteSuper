import { type FC, type ReactNode, useId } from "react";
import { useTranslation } from "react-i18next";
import { SYNC_CONTENT_OPTIONS } from "@/constants/clipboardTypeVisuals";
import type { SyncContentCategory } from "@/types/clipboard";
import { cn } from "@/utils/cn";
import { getMessageApi } from "@/utils/feedback";

interface SyncScopeRowProps {
  action: ReactNode;
  hint?: string;
  title: string;
}

export const SyncScopeRow: FC<SyncScopeRowProps> = (props) => {
  const { action, hint, title } = props;

  return (
    <div className="flex min-h-13 flex-wrap items-center justify-between gap-2 px-4 py-2.5">
      <div className="min-w-0">
        <div className="font-medium text-sm">{title}</div>
        {hint ? (
          <p className="m-0 mt-0.5 text-ant-secondary text-xs">{hint}</p>
        ) : null}
      </div>
      {action}
    </div>
  );
};

interface SyncCategoryPickerProps {
  disabled: boolean;
  onChange: (categories: SyncContentCategory[]) => void;
  selected: readonly SyncContentCategory[];
}

/** 共用同步类别的选择顺序、选中状态和最少选一项的校验。 */
export const SyncCategoryPicker: FC<SyncCategoryPickerProps> = (props) => {
  const { disabled, onChange, selected } = props;
  const { t } = useTranslation(["preferences", "clipboard"]);
  const categoriesId = useId();

  const choose = (value: SyncContentCategory) => {
    const next = SYNC_CONTENT_OPTIONS.filter((option) => {
      const checked = selected.includes(option.value);
      return option.value === value ? !checked : checked;
    }).map((option) => {
      return option.value;
    });
    if (next.length === 0) {
      getMessageApi().warning(t("syncScope.needCategory"));
      return;
    }

    onChange(next);
  };

  return (
    <fieldset
      aria-labelledby={categoriesId}
      className="m-0 min-w-0 border-0 px-4 py-3"
    >
      <div className="mb-2 flex flex-wrap items-baseline justify-between gap-2">
        <span className="font-medium text-sm" id={categoriesId}>
          {t("syncScope.categories")}
        </span>
        <span className="text-ant-secondary text-xs tabular-nums">
          {t("syncScope.selected", {
            count: selected.length,
            total: SYNC_CONTENT_OPTIONS.length,
          })}
        </span>
      </div>
      <div className="grid grid-cols-3 gap-1.5 md:grid-cols-4 lg:grid-cols-6">
        {SYNC_CONTENT_OPTIONS.map((option) => {
          const pressed = selected.includes(option.value);
          const handleClick = () => {
            choose(option.value);
          };

          return (
            <button
              aria-pressed={pressed}
              className={cn(
                "flex min-h-8 min-w-0 cursor-pointer items-center gap-1.5 rounded-1.5 border px-2 py-1 text-left text-sm transition-colors focus-visible:outline focus-visible:outline-ant-primary focus-visible:outline-offset-1 disabled:cursor-not-allowed disabled:opacity-60 motion-reduce:transition-none",
                {
                  "border-ant-border-secondary bg-ant-container enabled:hover:bg-ant-fill-quaternary":
                    !pressed,
                  "border-ant-primary-border bg-ant-primary-bg enabled:hover:border-ant-primary-border-hover":
                    pressed,
                },
              )}
              disabled={disabled}
              key={option.value}
              onClick={handleClick}
              type="button"
            >
              <i
                aria-hidden="true"
                className={cn(option.icon, "shrink-0", {
                  "text-ant-primary-text": pressed,
                  "text-ant-secondary": !pressed,
                })}
              />
              <span className="min-w-0 break-words">{t(option.labelKey)}</span>
            </button>
          );
        })}
      </div>
    </fieldset>
  );
};

interface SyncScopePanelProps {
  categoryPicker?: SyncCategoryPickerProps;
  children?: ReactNode;
  footer?: ReactNode;
  hint?: string;
  rangeControl: ReactNode;
  rangeHint?: string;
  settingId: string;
}

/** 云同步的范围设置，使用与设备直传相同的类别控件。 */
const SyncScopePanel: FC<SyncScopePanelProps> = (props) => {
  const {
    categoryPicker,
    children,
    footer,
    hint,
    rangeControl,
    rangeHint,
    settingId,
  } = props;
  const { t } = useTranslation("preferences");
  const headingId = useId();

  return (
    <section
      aria-labelledby={headingId}
      className="scroll-mt-5"
      data-preference-setting-id={settingId}
      id={settingId}
    >
      <header className="mb-2 flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="m-0 font-semibold text-base" id={headingId}>
          {t("syncScope.title")}
        </h2>
        {hint ? (
          <span className="text-ant-secondary text-xs">{hint}</span>
        ) : null}
      </header>
      <div className="divide-y divide-ant-split rounded-2.5 border border-ant-border-secondary bg-ant-container">
        <SyncScopeRow
          action={rangeControl}
          hint={rangeHint}
          title={t("syncScope.range")}
        />
        {categoryPicker ? <SyncCategoryPicker {...categoryPicker} /> : null}
        {children}
      </div>
      {footer}
    </section>
  );
};

export default SyncScopePanel;
