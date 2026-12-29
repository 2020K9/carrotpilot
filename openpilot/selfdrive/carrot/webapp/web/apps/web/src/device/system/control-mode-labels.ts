import type { Locale } from '@/shared/lib/shell-copy';

const ko = {
  title: '제어 방식 (코바)', mode: '제어 방식', rust: '러스트 (기본)', kova: '코바',
  hint: '크루즈를 끄고 정차하면 바로 바뀝니다(주행 중이거나 크루즈가 켜져 있으면 크루즈를 끄고 정차할 때 반영). 당근 내비·3D HUD·K9 제원은 그대로 유지됩니다.',
  kovaHint: '코바 세부 스위치입니다. 같은 방식으로 저장하며 다음 제어 프레임부터 반영됩니다.',
  switches: {
    KovaLaneCentering: '차로 가운데 보정 · 30km/h 이상',
    KovaLowSpeedCentering: '저속 가운데 맞춤 · 30km/h 미만 자동 학습',
    KovaCurveSlowdown: '커브 감속 · 굽은 길 앞 미리 감속',
    KovaApproachSlowdown: '조기 접근 감속 · 먼 앞차 미리 감속',
    KovaLaunchProfile: '정차 출발 · 회전 프로필',
  },
  reset: '저속 학습 초기화', resetHint: '저장된 저속 학습값을 지웁니다. 다음 시동부터 다시 학습합니다.',
  resetEmpty: '저장된 저속 학습값이 없습니다.',
  resetLead: '저속 학습값', resetConfirm: '저속 학습값을 지울까요? 다음 시동부터 처음부터 다시 배웁니다.',
  resetDone: '저속 학습값을 지웠습니다.', confirm: '지우기', cancel: '취소', close: '닫기',
  loading: '제어 방식 설정을 불러오는 중입니다.', loadFailed: '제어 방식 설정을 불러오지 못했습니다.',
  saveFailed: '저장하지 못했습니다. 다시 시도하세요.', saved: '저장했습니다. 정차 후 반영됩니다.',
  unsupported: '이 기기에서는 제어 방식을 바꿀 수 없습니다.',
};

export type ControlModeLabels = typeof ko;
const en: ControlModeLabels = {
  title: 'Controller (Kova)', mode: 'Controller', rust: 'Rust (default)', kova: 'Kova',
  hint: 'Applies once parked with cruise off (or when cruise is turned off while parked). Carrot navigation, 3D HUD and K9 vehicle data stay the same.',
  kovaHint: 'Kova switches. Saved the same way and applied from the next control frame.',
  switches: {
    KovaLaneCentering: 'Lane centring · 30 km/h and above',
    KovaLowSpeedCentering: 'Low-speed centring · learns below 30 km/h',
    KovaCurveSlowdown: 'Curve slowdown · slows before bends',
    KovaApproachSlowdown: 'Early approach slowdown · slows for far leads',
    KovaLaunchProfile: 'Launch and turn profile',
  },
  reset: 'Reset low-speed learning', resetHint: 'Clears the stored low-speed learned correction. It learns again from the next start.',
  resetEmpty: 'No low-speed learned value is stored.',
  resetLead: 'Low-speed learned value', resetConfirm: 'Clear the low-speed learned value? It starts learning again from the next start.',
  resetDone: 'Low-speed learned value cleared.', confirm: 'Clear', cancel: 'Cancel', close: 'Close',
  loading: 'Loading controller settings…', loadFailed: 'Could not load controller settings.',
  saveFailed: 'Could not save. Try again.', saved: 'Saved. Applies once parked.',
  unsupported: 'This device cannot change the controller here.',
};

const zh: ControlModeLabels = {
  title: '控制方式（Kova）', mode: '控制方式', rust: 'Rust（默认）', kova: 'Kova',
  hint: '关闭巡航并停车后立即生效（行驶中或巡航开启时，需关闭巡航并停车后生效）。Carrot 导航、3D HUD 和 K9 数据保持不变。',
  kovaHint: 'Kova 详细开关。保存方式相同，并从下一控制帧起生效。',
  switches: {
    KovaLaneCentering: '车道居中 · 30km/h 以上',
    KovaLowSpeedCentering: '低速居中 · 30km/h 以下自动学习',
    KovaCurveSlowdown: '弯道减速 · 转弯前提前减速',
    KovaApproachSlowdown: '提前接近减速 · 对远处前车提前减速',
    KovaLaunchProfile: '起步与转弯配置文件',
  },
  reset: '重置低速学习', resetHint: '清除已保存的低速学习值，下次启动后重新学习。',
  resetEmpty: '没有已保存的低速学习值。',
  resetLead: '低速学习值', resetConfirm: '清除低速学习值吗？下次启动后重新学习。',
  resetDone: '已清除低速学习值。', confirm: '清除', cancel: '取消', close: '关闭',
  loading: '正在加载控制方式设置…', loadFailed: '无法加载控制方式设置。',
  saveFailed: '保存失败，请重试。', saved: '已保存，停车后生效。',
  unsupported: '此设备无法在此更改控制方式。',
};

export const labels: Record<Locale, ControlModeLabels> = { ko, en, 'zh-Hans': zh };
