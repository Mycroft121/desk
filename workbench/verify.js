// 用真实 CLI 数据验证计算逻辑
const CIRC = 2 * Math.PI * 82;
const state = { used: 0.21893093986666665, reset: 1798819200000 };

const remain = (1 - state.used) * 100;
const usedPct = state.used * 100;
const color = remain <= 20 ? '红 #dc2626' : (remain <= 40 ? '橙 #d97706' : '蓝 #2563eb');
const dashoffset = CIRC * state.used;

const resetDate = new Date(state.reset);
const fmt = resetDate.getFullYear() + '-' +
  String(resetDate.getMonth() + 1).padStart(2, '0') + '-' +
  String(resetDate.getDate()).padStart(2, '0');

const today = new Date(2026, 11, 14);
const left = Math.round((new Date(resetDate).setHours(0,0,0,0) - today.setHours(0,0,0,0)) / 86400000);

console.log('=== 真实数据渲染结果 ===');
console.log('已用百分比:', usedPct.toFixed(1) + '%');
console.log('剩余百分比:', remain.toFixed(1) + '%');
console.log('环颜色:', color);
console.log('环偏移量:', dashoffset.toFixed(1), '/ 周长', CIRC.toFixed(1));
console.log('重置日期:', fmt);
console.log('距重置:', left, '天');
console.log('');
console.log('=== 边界检查 ===');
[0, 0.2189, 0.6, 0.85, 1].forEach(u => {
  const r = (1 - u) * 100;
  const c = r <= 20 ? '红' : (r <= 40 ? '橙' : '蓝');
  console.log('used=' + (u*100).toFixed(0) + '% -> 剩余' + r.toFixed(0) + '% 显示' + c + '色');
});
