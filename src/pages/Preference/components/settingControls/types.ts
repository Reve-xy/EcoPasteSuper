import type { PreferenceSettingChangeHandler } from "../../types/preferences";

export interface ControlProps {
  disabled: boolean;
  labelledBy?: string;
  onChange: PreferenceSettingChangeHandler;
}
