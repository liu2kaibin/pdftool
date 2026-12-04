/**
 * paramsFrom regions 组装断言（issue #12）。
 * 运行：node scripts/params-regions.test.mts（Node >= 22.6 原生 TS 类型剥离，无需额外依赖）。
 * tsc -b 的 include 只有 src/，此文件不参与前端构建，仅作独立断言。
 */
import assert from "node:assert/strict";
import { findAction, paramsFrom, type RegionInput } from "../src/actions.ts";

const action = findAction("edit.delete_region");
assert.ok(action, "edit.delete_region action must exist");

const regions: (RegionInput | null)[] = [
  { page: 3, rect: [10, 20, 110, 40] },
  { page: 3, rect: [50, 300, 250, 360] },
  null, // 画布矩形转换失败（无页面高度）时产生，应被过滤
  { page: 0, rect: [1, 2, 3, 4] }, // 非法页码应被过滤
  { page: 2, rect: [1, 2, 3] }, // 矩形长度不足应被过滤
];

// 1) 画布多区域：regions 数组长度与结构，且不再携带顶层 rect/page
const multi = paramsFrom(action, { page: "3", rect: "" }, regions);
assert.ok(Array.isArray(multi.regions), "regions must be an array");
assert.equal((multi.regions as unknown[]).length, 2, "invalid regions must be filtered out");
assert.deepEqual(multi.regions, [
  { page: 3, rect: [10, 20, 110, 40] },
  { page: 3, rect: [50, 300, 250, 360] },
]);
assert.equal(multi.rect, undefined, "top-level rect must be removed");
assert.equal(multi.page, undefined, "top-level page must be removed");

// 2) 向后兼容：无画布区域时回退表单单矩形（page + rect）
const single = paramsFrom(action, { page: "2", rect: "5,6,7,8" });
assert.deepEqual(single.regions, [{ page: 2, rect: [5, 6, 7, 8] }]);

// 3) 第三参数为空数组时同样回退单矩形
const fallback = paramsFrom(action, { page: "1", rect: "[0, 0, 100, 50]" }, []);
assert.deepEqual(fallback.regions, [{ page: 1, rect: [0, 0, 100, 50] }]);

// 4) 全都没有时不产生 regions
const empty = paramsFrom(action, { page: "1", rect: "" });
assert.equal(empty.regions, undefined);

// 5) 其他动作不受第三参数影响：annot.markup 仍走自己的 rect 数组
const markup = findAction("annot.markup");
assert.ok(markup);
const markupParams = paramsFrom(markup, { page: "1", rect: "1,2,3,4" }, regions);
assert.deepEqual(markupParams.rect, [1, 2, 3, 4]);
assert.equal(markupParams.regions, undefined);

// 6) edit.move_paths：rect 转数组 + dx/dy 转数字；空串不产生键（后端默认值兑底）
const moveAction = findAction("edit.move_paths");
assert.ok(moveAction, "edit.move_paths action must exist");
const moved = paramsFrom(moveAction, { page: "2", rect: "10,20,110,40", dx: "-7.5", dy: "3" });
assert.deepEqual(moved.rect, [10, 20, 110, 40]);
assert.equal(moved.dx, -7.5);
assert.equal(moved.dy, 3);
const movedEmpty = paramsFrom(moveAction, { page: "1", rect: "", dx: "", dy: "" });
assert.equal(movedEmpty.dx, undefined);
assert.equal(movedEmpty.dy, undefined);
assert.equal(movedEmpty.rect, undefined, "empty rect must be dropped");

// 7) images.set_opacity：opacity 转数字；image 名字透传
const opacityAction = findAction("images.set_opacity");
assert.ok(opacityAction, "images.set_opacity action must exist");
const opacity = paramsFrom(opacityAction, { page: "1", image: "Im0", opacity: "0.75" });
assert.equal(opacity.image, "Im0");
assert.equal(opacity.opacity, 0.75);
const opacityDefault = paramsFrom(opacityAction, { page: "1", image: "Im0", opacity: "" });
assert.equal(opacityDefault.opacity, undefined, "empty opacity must fall back to backend default");

console.log("params-regions assertions: all passed");
