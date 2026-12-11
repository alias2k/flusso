import {
  Background,
  type Edge,
  MiniMap,
  type Node,
  Panel,
  ReactFlow,
  useEdgesState,
  useNodes,
  useNodesInitialized,
  useNodesState,
  useReactFlow,
} from "@xyflow/react";
// React Flow's stylesheet is imported (layered) from index.css, not here — a JS
// import is unlayered and would beat our `@layer components` handle overrides.
import { useEffect, useRef, useState } from "react";
import { ChevronsDownUp, ChevronsUpDown, Lock, Maximize2, Unlock, ZoomIn, ZoomOut } from "lucide-react";
import { SCALAR_TYPES } from "../api";
import {
  autoLayout,
  clearOverrides,
  loadMinimap,
  loadOverrides,
  loadViewport,
  saveMinimap,
  saveOverride,
  saveViewport,
} from "../model/layout";
import { suggestRelations } from "../model/relations";
import { type DocNode, nodeIdAt, projectGraph } from "../model/tree";
import { useT } from "../i18n";
import { useDesign } from "../state";
import { useDesignStore } from "../store/design";
import { edgeColor } from "../theme";
import { Button } from "@flusso/ui/components/button";
import { cn } from "@flusso/ui/cn";
import { DocNodeView } from "./DocNodeView";
import { Hint } from "./Hint";
import { Icon } from "./Icon";

const nodeTypes = { doc: DocNodeView };

export function Canvas() {
  const { schema, indexName, select, catalog, collapsed } = useDesign();
  const [nodes, setNodes, onNodesChange] = useNodesState<Node>([]);
  const [edges, setEdges, onEdgesChange] = useEdgesState<Edge>([]);
  // The minimap's shown state is remembered per index. Toggling persists it, and
  // switching index re-loads that index's preference.
  const [showMap, setShowMap] = useState(() => loadMinimap(indexName));
  const [locked, setLocked] = useState(false);
  useEffect(() => {
    setShowMap(loadMinimap(indexName));
  }, [indexName]);
  const toggleMap = () =>
    setShowMap((m) => {
      saveMinimap(indexName, !m);
      return !m;
    });

  // Estimate a node's rendered height so the auto-layout reserves the right
  // vertical band (header + column rows, capped by the scroll area, + footer).
  // The footer is a fixed height: the add-menu row, plus one row for the
  // suggestion picker when the table has any FK suggestions (they collapse into
  // a single trigger, so its size no longer tracks the suggestion count).
  const estimateHeight = (n: DocNode): number => {
    const tableCols = catalog?.catalog.tables.find((t) => t.name === n.table)?.columns ?? [];
    const catalogNames = new Set(tableCols.map((c) => c.name));
    const special = n.leaves.filter(
      (l) => !((SCALAR_TYPES as string[]).includes(l.kind) && l.column && catalogNames.has(l.column)),
    ).length;
    const rows = (tableCols.length || n.leaves.length) + special;
    const colsH = Math.min(rows * 36 + 12, 280);
    const hasSuggestions = catalog ? suggestRelations(catalog, n.table).length > 0 : false;
    const footerH = 76 + (hasSuggestions ? 34 : 0);
    return 64 + colsH + footerH;
  };

  // Re-project the tree to nodes/edges on every schema change, but *keep each
  // existing node's current position* (node ids are stable across re-indexing)
  // — only brand-new nodes get an estimated slot. So a field edit never moves anything, and this never clobbers the
  // measured layout (below) or a manual drag. Deliberately NOT keyed on
  // `catalog`: it arrives async, and re-running here would reset positions.
  useEffect(() => {
    const graph = projectGraph(schema);
    const auto = autoLayout(graph.nodes, estimateHeight);
    const overrides = loadOverrides(indexName);
    // An existing node keeps what React Flow knows of it (its measured size,
    // its selection): a node without them is hidden until it is measured
    // again, so a press landing in that moment (the second click of a double
    // click right after a rename applied) would reach the pane instead.
    setNodes((prev) => {
      const before = new Map(prev.map((n) => [n.id, n]));
      return graph.nodes.map((n) => {
        const old = before.get(n.id);
        return {
          ...old,
          id: n.id,
          type: "doc",
          position: overrides[n.id] ?? old?.position ?? auto[n.id] ?? { x: 0, y: 0 },
          data: { node: n },
        };
      });
    });
    setEdges(
      graph.edges.map((e) => ({
        id: e.id,
        source: e.source,
        target: e.target,
        label: e.label,
        animated: true, // flusso = flow: the current runs source → document
        style: { stroke: edgeColor(e.label), strokeWidth: 1.5 },
      })),
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [schema, indexName, setNodes, setEdges]);

  // Estimates can't know real heights, so re-run the tidy layout keyed on the
  // *measured* heights themselves: whenever a node's real height changes — the
  // catalog loading (its columns fill in the rows), adding/removing a field,
  // switching index — re-tidy with the true heights. Renames/type changes don't
  // change height, so they don't reshuffle. Position-only updates don't change
  // the signature, so this never loops. Manual drags (overrides) still win.
  const laidOut = useRef("");
  useEffect(() => {
    if (!nodes.length || nodes.some((n) => !n.measured?.height)) return; // wait for measurement
    const sig = `${indexName}|${nodes
      .map((n) => `${n.id}:${Math.round(n.measured?.height ?? 0)}`)
      .sort()
      .join(",")}`;
    if (sig === laidOut.current) return;
    laidOut.current = sig;
    const docNodes = nodes.map((n) => (n.data as { node: DocNode }).node);
    const heights = new Map(nodes.map((n) => [n.id, n.measured?.height ?? 0]));
    const auto = autoLayout(docNodes, (dn) => heights.get(dn.id) ?? 300);
    const overrides = loadOverrides(indexName);
    setNodes((current) => current.map((n) => ({ ...n, position: overrides[n.id] ?? auto[n.id] ?? n.position })));
  }, [nodes, indexName, setNodes]);

  // Drop manual positions and re-tidy from the measured heights.
  const resetLayout = () => {
    clearOverrides(indexName);
    const docNodes = nodes.map((n) => (n.data as { node: DocNode }).node);
    const heights = new Map(nodes.map((n) => [n.id, n.measured?.height ?? 0]));
    const auto = autoLayout(docNodes, (dn) => heights.get(dn.id) ?? 300);
    laidOut.current = "";
    setNodes((current) => current.map((n) => ({ ...n, position: auto[n.id] ?? n.position })));
  };

  return (
    <ReactFlow
      nodes={nodes}
      edges={edges}
      nodeTypes={nodeTypes}
      onNodesChange={onNodesChange}
      onEdgesChange={onEdgesChange}
      onNodeDragStop={(_, node) => saveOverride(indexName, node.id, node.position.x, node.position.y)}
      onMoveEnd={(_, vp) => saveViewport(indexName, vp)}
      onPaneClick={() => select(null)}
      onEdgeClick={(_, edge) => {
        const target = nodes.find((n) => n.id === edge.target);
        if (target) {
          const dn = (target.data as { node: DocNode }).node;
          select(dn.path.length ? { kind: "node", path: dn.path } : { kind: "root" });
        }
      }}
      minZoom={0.2}
      nodesDraggable={!locked}
      elevateEdgesOnSelect={false}
    >
      <Background />
      <NodeControls
        allCollapsed={nodes.length > 0 && nodes.every((n) => collapsed.has(n.id))}
        locked={locked}
        onToggleLock={() => setLocked((l) => !l)}
        onReset={resetLayout}
      />
      <ViewControls />
      <MinimapToggle showMap={showMap} onToggle={toggleMap} />
      {/* Sits under its top-left toggle (offset clears the button). */}
      {showMap && <MiniMap pannable zoomable position="top-left" style={{ marginTop: "3rem" }} />}
      <RestoreViewport index={indexName} />
      <FocusOnRequest />
    </ReactFlow>
  );
}

// Active-toggle styling: a pressed toggle (lock, minimap) reads clearly as "on".
const TOGGLE_ON =
  "border-primary bg-accent-surface text-primary hover:bg-accent-surface-strong hover:text-accent-on-surface";

/// Layout & node controls, bottom-left: one collapse⟷expand-all toggle (colours
/// when the whole graph is collapsed), re-tidy the layout, and lock node
/// dragging (also a toggle). `allCollapsed` drives what the toggle does next.
function NodeControls({
  allCollapsed,
  locked,
  onToggleLock,
  onReset,
}: {
  allCollapsed: boolean;
  locked: boolean;
  onToggleLock: () => void;
  onReset: () => void;
}) {
  const { t } = useT();
  const collapseAll = useDesignStore((s) => s.collapseAll);
  const expandAll = useDesignStore((s) => s.expandAll);
  const label = allCollapsed ? t("canvas.expandAll") : t("canvas.collapseAll");
  return (
    <Panel position="bottom-left">
      <div className="flex flex-col gap-1.5">
        <Hint label={label} side="right">
          <Button
            variant="secondary"
            size="icon-sm"
            aria-label={label}
            aria-pressed={allCollapsed}
            className={cn(allCollapsed && TOGGLE_ON)}
            onClick={() => (allCollapsed ? expandAll() : collapseAll())}
          >
            {allCollapsed ? <ChevronsUpDown /> : <ChevronsDownUp />}
          </Button>
        </Hint>
        <Hint label={t("canvas.resetLayout")} side="right">
          <Button variant="secondary" size="icon-sm" aria-label={t("canvas.resetLayout")} onClick={onReset}>
            <Icon name="tidy" />
          </Button>
        </Hint>
        <Hint label={locked ? t("canvas.unlock") : t("canvas.lock")} side="right">
          <Button
            variant="secondary"
            size="icon-sm"
            aria-label={locked ? t("canvas.unlock") : t("canvas.lock")}
            aria-pressed={locked}
            className={cn(locked && TOGGLE_ON)}
            onClick={onToggleLock}
          >
            {locked ? <Lock /> : <Unlock />}
          </Button>
        </Hint>
      </div>
    </Panel>
  );
}

/// Viewport controls, bottom-right: zoom and fit. Lives inside `<ReactFlow>` for
/// the zoom hooks.
function ViewControls() {
  const { t } = useT();
  const { zoomIn, zoomOut, fitView } = useReactFlow();
  return (
    // Lifted above React Flow's bottom-right attribution link so its lowest
    // button never overlaps it (accidental clicks).
    <Panel position="bottom-right" style={{ marginBottom: "1.75rem" }}>
      <div className="flex flex-col gap-1.5">
        <Hint label={t("canvas.zoomIn")} side="left">
          <Button variant="secondary" size="icon-sm" aria-label={t("canvas.zoomIn")} onClick={() => void zoomIn()}>
            <ZoomIn />
          </Button>
        </Hint>
        <Hint label={t("canvas.zoomOut")} side="left">
          <Button variant="secondary" size="icon-sm" aria-label={t("canvas.zoomOut")} onClick={() => void zoomOut()}>
            <ZoomOut />
          </Button>
        </Hint>
        <Hint label={t("canvas.fitView")} side="left">
          <Button variant="secondary" size="icon-sm" aria-label={t("canvas.fitView")} onClick={() => void fitView()}>
            <Maximize2 />
          </Button>
        </Hint>
      </div>
    </Panel>
  );
}

/// The minimap toggle, top-left on its own: it reveals an overview rather than
/// controlling the viewport, so it sits apart from the zoom/fit cluster.
/// Colours when the minimap is shown.
function MinimapToggle({ showMap, onToggle }: { showMap: boolean; onToggle: () => void }) {
  const { t } = useT();
  return (
    <Panel position="top-left">
      <Hint label={showMap ? t("canvas.hideMinimap") : t("canvas.showMinimap")} side="right">
        <Button
          variant="secondary"
          size="icon-sm"
          aria-label={showMap ? t("canvas.hideMinimap") : t("canvas.showMinimap")}
          aria-pressed={showMap}
          className={cn(showMap && TOGGLE_ON)}
          onClick={onToggle}
        >
          <Icon name="map" />
        </Button>
      </Hint>
    </Panel>
  );
}

/// Restore each index's saved pan/zoom — on first load *and* on index switch, so
/// a reload doesn't reset it. Gated on `useNodesInitialized`: applied once the
/// nodes are measured, which is why it replaces the `fitView` prop (that prop
/// fits after measurement and would clobber a restore done any earlier). With
/// nothing saved it fits instead. Runs once per index (edits don't refit).
function RestoreViewport({ index }: { index: string }) {
  const { setViewport, fitView } = useReactFlow();
  const ready = useNodesInitialized();
  const appliedFor = useRef<string | null>(null);
  useEffect(() => {
    if (!ready || appliedFor.current === index) return;
    appliedFor.current = index;
    const vp = loadViewport(index);
    if (vp) void setViewport(vp);
    else void fitView({ duration: 300 });
  }, [ready, index, setViewport, fitView]);
  return null;
}

/// Consumes a pending focus request from the store (set by the global command
/// palette, which lives outside React Flow): pans/zooms the canvas to the
/// requested node, expanding it if collapsed, then clears the request. Waits for
/// the node to be projected (e.g. after switching index) before acting. Lives
/// inside <ReactFlow> for the flow instance.
function FocusOnRequest() {
  const { getNode, fitView } = useReactFlow();
  const nodes = useNodes();
  const { schema, indexName, collapsed, toggleCollapsed } = useDesign();
  const focus = useDesignStore((s) => s.focus);
  const clearFocus = useDesignStore((s) => s.clearFocus);
  useEffect(() => {
    if (!focus) return;
    if (focus.index !== indexName) return;
    const id = nodeIdAt(schema, focus.path);
    if (!getNode(id)) return; // not projected yet — re-runs when `nodes` changes
    if (collapsed.has(id)) toggleCollapsed(id);
    void fitView({ nodes: [{ id }], duration: 300, maxZoom: 1 });
    clearFocus();
  }, [focus, schema, indexName, nodes, getNode, fitView, collapsed, toggleCollapsed, clearFocus]);
  return null;
}
