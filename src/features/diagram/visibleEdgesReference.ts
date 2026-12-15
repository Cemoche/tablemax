// The culling of links as it was before the grid of #535: every link of the model, looked at on
// every call. The reference the indexed `visibleEdges` must agree with. Test code only.

import { edgeBounds, edgeGeometry, type EdgeGeometry, edgeReach, type Lod, type Scene } from "./scene";
import type { DiagramEdge, Rect } from "./types";
import { inflate, intersects } from "./viewport";

export function visibleEdgesLinear(
  scene: Scene,
  r: Rect,
  lod: Lod,
  margin = 0,
): { edge: DiagramEdge; geometry: EdgeGeometry }[] {
  const out: { edge: DiagramEdge; geometry: EdgeGeometry }[] = [];
  const view = inflate(r, margin);
  for (const edge of scene.model.edges) {
    const reach = edgeReach(scene, edge);
    if (!reach || !intersects(reach, view)) continue;
    const geometry = edgeGeometry(scene, edge, lod);
    if (geometry && intersects(edgeBounds(geometry), view)) out.push({ edge, geometry });
  }
  return out;
}
