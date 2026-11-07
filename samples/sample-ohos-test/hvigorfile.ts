import { appTasks } from '@ohos/hvigor-ohos-plugin';

// The project entry point: `appTasks` builds every module declared in
// build-profile.json5. The only module is `entry`, a HAP.
export default {
  system: appTasks,
  plugins: []
};
