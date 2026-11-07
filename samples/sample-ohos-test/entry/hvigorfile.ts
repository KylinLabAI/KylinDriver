import { hapTasks } from '@ohos/hvigor-ohos-plugin';

// One HAP module. `hapTasks` compiles `src/main/ets` with the ArkTS compiler
// and packs the resources declared in `module.json5`.
export default {
  system: hapTasks,
  plugins: []
};
