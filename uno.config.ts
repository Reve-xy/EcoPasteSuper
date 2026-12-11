import {
  defineConfig,
  presetIcons,
  presetWind4,
  transformerDirectives,
  transformerVariantGroup,
} from "unocss";
import { CATEGORY_GROUP_OPTIONS } from "./src/pages/Clipboard/components/groupCategories";
import { presetAntdColors } from "./src/unocss/presetAntdColors";

export default defineConfig({
  presets: [presetWind4(), presetAntdColors(), presetIcons()],
  safelist: CATEGORY_GROUP_OPTIONS.map((option) => {
    return option.icon;
  }),
  transformers: [
    transformerVariantGroup(),
    transformerDirectives({
      applyVariable: ["--uno"],
    }),
  ],
});
