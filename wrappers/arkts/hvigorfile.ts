import { harTasks } from '@ohos/hvigor-ohos-plugin';

// A library module: `harTasks` is what turns `src/**` + `libs/arm64-v8a/**`
// into a `.har`. There is no `hapTasks` here because this package is consumed
// by a host app rather than installed on its own.
export default {
  system: harTasks,
  plugins: []
};
