import type { Locale } from '@/shared/lib/shell-copy';

const ko = {
  title: '제어 방식 (코바)', mode: '제어 방식', rust: '러스트 (기본)', kova: '코바',
  hint: '저장하면 바로 반영됩니다. 모드별 설정은 자동으로 저장·복원됩니다. 당근 내비·3D HUD·K9 제원은 그대로 유지됩니다.',
  kovaHint: '코바 세부 스위치입니다. 저장하면 바로 반영됩니다.',
  switches: {
    KovaLaneCentering: '차로 가운데 보정 · 30km/h 이상',
    KovaLowSpeedCentering: '저속 가운데 맞춤 · 30km/h 미만 자동 학습',
    KovaCurveSlowdown: '커브 감속 · 굽은 길 앞 미리 감속',
    KovaApproachSlowdown: '조기 접근 감속 · 먼 앞차 미리 감속',
    KovaLaunchProfile: '정차 출발 · 회전 프로필',
  },
  reset: '저속 학습 초기화', resetHint: '저장된 저속 학습값을 지웁니다. 실행 중에도 초기화를 요청해 다시 학습합니다.',
  resetEmpty: '저장된 저속 학습값이 없습니다.',
  resetLead: '저속 학습값', resetConfirm: '저속 학습값을 지울까요? 실행 중에도 초기화를 요청해 다시 배웁니다.',
  resetDone: '저속 학습값을 지웠습니다.', confirm: '지우기', cancel: '취소', close: '닫기',
  loading: '제어 방식 설정을 불러오는 중입니다.', loadFailed: '제어 방식 설정을 불러오지 못했습니다.',
  saveFailed: '저장하지 못했습니다. 다시 시도하세요.', saved: '저장했습니다. 바로 반영됩니다.',
  unsupported: '이 기기에서는 제어 방식을 바꿀 수 없습니다.',
};

export type ControlModeLabels = typeof ko;
const en: ControlModeLabels = {
  title: 'Controller (Kova)', mode: 'Controller', rust: 'Rust (default)', kova: 'Kova',
  hint: 'Applies immediately when saved. Each mode’s settings are saved and restored automatically. Carrot navigation, 3D HUD and K9 vehicle data stay the same.',
  kovaHint: 'Kova switches. They apply immediately when saved.',
  switches: {
    KovaLaneCentering: 'Lane centring · 30 km/h and above',
    KovaLowSpeedCentering: 'Low-speed centring · learns below 30 km/h',
    KovaCurveSlowdown: 'Curve slowdown · slows before bends',
    KovaApproachSlowdown: 'Early approach slowdown · slows for far leads',
    KovaLaunchProfile: 'Launch and turn profile',
  },
  reset: 'Reset low-speed learning', resetHint: 'Clears the stored low-speed learned correction. Requests a live reset without restarting.',
  resetEmpty: 'No low-speed learned value is stored.',
  resetLead: 'Low-speed learned value', resetConfirm: 'Clear the low-speed learned value? A live reset is requested without restarting.',
  resetDone: 'Low-speed learned value cleared.', confirm: 'Clear', cancel: 'Cancel', close: 'Close',
  loading: 'Loading controller settings…', loadFailed: 'Could not load controller settings.',
  saveFailed: 'Could not save. Try again.', saved: 'Saved. Applies immediately.',
  unsupported: 'This device cannot change the controller here.',
};

const zh: ControlModeLabels = {
  title: '控制方式（Kova）', mode: '控制方式', rust: 'Rust（默认）', kova: 'Kova',
  hint: '保存后立即生效。各模式的设置会自动保存和恢复。Carrot 导航、3D HUD 和 K9 数据保持不变。',
  kovaHint: 'Kova 详细开关。保存后立即生效。',
  switches: {
    KovaLaneCentering: '车道居中 · 30km/h 以上',
    KovaLowSpeedCentering: '低速居中 · 30km/h 以下自动学习',
    KovaCurveSlowdown: '弯道减速 · 转弯前提前减速',
    KovaApproachSlowdown: '提前接近减速 · 对远处前车提前减速',
    KovaLaunchProfile: '起步与转弯配置文件',
  },
  reset: '重置低速学习', resetHint: '清除已保存的低速学习值，请求立即重置，无需重新启动。',
  resetEmpty: '没有已保存的低速学习值。',
  resetLead: '低速学习值', resetConfirm: '清除低速学习值吗？请求立即重置，无需重新启动。',
  resetDone: '已清除低速学习值。', confirm: '清除', cancel: '取消', close: '关闭',
  loading: '正在加载控制方式设置…', loadFailed: '无法加载控制方式设置。',
  saveFailed: '保存失败，请重试。', saved: '已保存，立即生效。',
  unsupported: '此设备无法在此更改控制方式。',
};

export const labels: Record<Locale, ControlModeLabels> = { ko, en, 'zh-Hans': zh };
