import React, { useDeferredValue, useMemo } from "react";
import { AlertCircle, Image as ImageIcon, Repeat2 } from "lucide-react";
import { SafeMarkdownPreview } from "@/components/stream/SafeMarkdownPreview";
import {
  mapMarkdownToDocxLayout,
  type MappedDocxPreviewData,
} from "@/lib/docxPreviewMapper";
import type {
  DocxCellLayout,
  DocxTableLayout,
  DocxTemplateLayout,
} from "@/types/mote";

interface DocxLayoutPreviewProps {
  layout: DocxTemplateLayout;
  /** 唯一内容事实源：AI 蒸馏并支持手动微调的 Markdown 骨架；传入后表格内所有槽位实时与骨架联动 */
  markdownBody?: string;
  vaultPath?: string;
  headerOverride?: string | null;
  footerOverride?: string | null;
}

/**
 * 原版 Word (.docx) 表格样式母版的高保真空模板预览（单一事实源驱动）。
 * - 物理壳子来自原 Word 母版（合并单元格、双线外框、表头底色、列宽比例、页眉页脚与 Logo）；
 * - 格内展示的占位、子小节与动态行文案实时取自 `markdownBody`（即「编辑骨架」与「笔记分段预览」的同一份 Markdown），
 *   彻底杜绝两边不一致或残留原样例人名，且用户在「编辑骨架」微调后即时同步预览与导出校验。
 */
export const DocxLayoutPreview = React.memo(function DocxLayoutPreview({
  layout,
  markdownBody,
  vaultPath = "",
  headerOverride,
  footerOverride,
}: DocxLayoutPreviewProps) {
  const deferredMarkdownBody = useDeferredValue(markdownBody);

  const effectiveHeader =
    headerOverride !== undefined
      ? headerOverride?.trim() || null
      : layout.header_text?.trim() || null;
  const effectiveFooter =
    footerOverride !== undefined
      ? footerOverride?.trim() || null
      : layout.footer_text?.trim() || null;

  const mapped = useMemo<MappedDocxPreviewData | null>(() => {
    const trimmed = deferredMarkdownBody?.trim();
    if (!trimmed) return null;
    return mapMarkdownToDocxLayout(layout, trimmed);
  }, [layout, deferredMarkdownBody]);

  return (
    <div className="space-y-2">
      {mapped && mapped.unmatchedFieldKeys.length > 0 && (
        <div className="flex items-start gap-2 rounded-lg border border-amber-300/80 bg-amber-50/90 px-3 py-2 text-[11px] leading-snug text-amber-900">
          <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-600" />
          <div>
            当前骨架未包含原 Word 表格中的字段：
            <span className="font-medium">
              {mapped.unmatchedFieldKeys.join("、")}
            </span>
            （导出 Word 时这些格子将保持留空；如需填充，可在「编辑骨架」中保留对应字段名）。
          </div>
        </div>
      )}

      <div className="overflow-hidden rounded-xl border border-slate-300/90 bg-white text-slate-900 shadow-[0_2px_12px_rgba(15,23,42,0.06)]">
        {/* 模拟 Word 页眉（含公司 Logo / 图片保留提示） */}
        {(effectiveHeader || layout.has_header_media) && (
          <div className="flex items-center justify-between gap-3 border-b border-slate-200 bg-slate-50/80 px-4 py-2 text-[11px] text-slate-500">
            {layout.has_header_media ? (
              <span className="inline-flex items-center gap-1 rounded bg-sky-50 px-1.5 py-0.5 text-[10px] font-medium text-sky-700 ring-1 ring-sky-200">
                <ImageIcon className="h-3 w-3" />
                <span>已保留原页眉 Logo / 图片</span>
              </span>
            ) : (
              <span />
            )}
            {effectiveHeader && (
              <span className="truncate text-right font-normal text-slate-500">
                {effectiveHeader}
              </span>
            )}
          </div>
        )}

        {/* 原 Word 表格主体 */}
        <div className="space-y-4 p-4">
          {layout.tables.map((table) => (
            <DocxTableCanvas
              key={table.table_index}
              table={table}
              mapped={mapped}
              vaultPath={vaultPath}
            />
          ))}
        </div>

        {/* 模拟 Word 页脚 */}
        {(effectiveFooter || layout.has_footer_media) && (
          <div className="flex items-center justify-center gap-2 border-t border-slate-200 bg-slate-50/80 px-4 py-2 text-[11px] text-slate-500">
            {layout.has_footer_media && (
              <span className="inline-flex items-center gap-1 rounded bg-sky-50 px-1.5 py-0.5 text-[10px] font-medium text-sky-700 ring-1 ring-sky-200">
                <ImageIcon className="h-3 w-3" />
                <span>已保留原页脚图片</span>
              </span>
            )}
            {effectiveFooter && <span className="truncate">{effectiveFooter}</span>}
          </div>
        )}
      </div>
    </div>
  );
});

function DocxTableCanvas({
  table,
  mapped,
  vaultPath,
}: {
  table: DocxTableLayout;
  mapped: MappedDocxPreviewData | null;
  vaultPath: string;
}) {
  const visibleRows = table.rows.filter((r) => r.kind !== "dropped_sample_row");
  const hasDouble = Boolean(table.has_double_border);

  return (
    <div className="overflow-x-auto">
      <table
        className={`w-full table-fixed border-collapse text-[12px] leading-snug text-slate-800 ${
          hasDouble
            ? "border-[3px] border-double border-slate-800"
            : "border border-slate-400"
        }`}
      >
        {table.col_width_percents.length > 0 && (
          <colgroup>
            {table.col_width_percents.map((pct, idx) => (
              <col key={idx} style={{ width: `${pct}%` }} />
            ))}
          </colgroup>
        )}
        <tbody>
          {visibleRows.map((row) => {
            if (row.kind === "spacer") {
              return (
                <tr key={row.row_index} className="h-4 bg-white">
                  {row.cells
                    .filter((c) => !c.vmerge_continue)
                    .map((cell) => (
                      <td
                        key={cell.cell_index}
                        colSpan={cell.colspan > 1 ? cell.colspan : undefined}
                        rowSpan={cell.rowspan > 1 ? cell.rowspan : undefined}
                        className="border border-slate-300/80 px-2 py-1"
                      />
                    ))}
                </tr>
              );
            }

            const isDynamicRow = row.kind === "dynamic_template_row";
            const mappedDynRows =
              isDynamicRow && mapped
                ? mapped.dynamicRows.get(`${table.table_index}:${row.row_index}`) ??
                  []
                : [];
            const dynRowList =
              isDynamicRow && mappedDynRows.length > 0 ? mappedDynRows : [null];

            return dynRowList.map((dynValues, dynRowIdx) => (
              <tr
                key={`${row.row_index}-${dynRowIdx}`}
                className={isDynamicRow ? "bg-sky-50/25" : undefined}
              >
                {row.cells
                  .filter((c) => !c.vmerge_continue)
                  .map((cell, visibleIdx, visibleArr) => {
                    const coord = `${table.table_index}:${row.row_index}:${cell.cell_index}`;
                    const isLastCellInDynamicRow =
                      isDynamicRow &&
                      dynRowIdx === dynRowList.length - 1 &&
                      visibleIdx === visibleArr.length - 1;
                    const dynCellText =
                      dynValues && dynValues[cell.cell_index] !== undefined
                        ? dynValues[cell.cell_index]
                        : undefined;

                    return (
                      <td
                        key={cell.cell_index}
                        colSpan={cell.colspan > 1 ? cell.colspan : undefined}
                        rowSpan={cell.rowspan > 1 ? cell.rowspan : undefined}
                        style={{
                          backgroundColor: cell.bg_color || undefined,
                          textAlign:
                            cell.align === "center"
                              ? "center"
                              : cell.align === "right"
                                ? "right"
                                : "left",
                        }}
                        className="border border-slate-400/90 px-2.5 py-2 align-top break-words"
                      >
                        <DocxCellContent
                          cell={cell}
                          coord={coord}
                          mapped={mapped}
                          vaultPath={vaultPath}
                          dynCellText={dynCellText}
                          showDynamicBadge={isLastCellInDynamicRow}
                        />
                      </td>
                    );
                  })}
              </tr>
            ));
          })}
        </tbody>
      </table>
    </div>
  );
}

/** 将包含 `【...】` 占位的文本渲染为精致的虚线占位胶囊，其余按普通文本呈现 */
function RenderInlineSlotValue({ text }: { text: string }) {
  const trimmed = text.trim();
  if (!trimmed) return null;

  // 若整段文本由 `【...】` 包裹，直接渲染为单个胶囊
  const parts = trimmed.split(/(【[^】]+】)/g).filter(Boolean);
  if (parts.length === 1 && !parts[0].startsWith("【")) {
    return (
      <span className="inline-block rounded border border-dashed border-sky-300/90 bg-sky-50/60 px-1.5 py-0.5 text-[11.5px] text-sky-800/90">
        {parts[0]}
      </span>
    );
  }

  return (
    <span className="inline-flex flex-wrap items-center gap-1 text-[11.5px] leading-relaxed text-slate-800">
      {parts.map((part, idx) =>
        part.startsWith("【") && part.endsWith("】") ? (
          <span
            key={idx}
            className="inline-block rounded border border-dashed border-sky-300/90 bg-sky-50/70 px-1.5 py-0.5 text-[11px] text-sky-800/90"
          >
            {part.slice(1, -1)}
          </span>
        ) : (
          <span key={idx} className="whitespace-pre-wrap">
            {part}
          </span>
        ),
      )}
    </span>
  );
}

function DocxCellContent({
  cell,
  coord,
  mapped,
  vaultPath,
  dynCellText,
  showDynamicBadge,
}: {
  cell: DocxCellLayout;
  coord: string;
  mapped: MappedDocxPreviewData | null;
  vaultPath: string;
  dynCellText?: string;
  showDynamicBadge: boolean;
}) {
  if (cell.role === "spacer") {
    return <span className="inline-block h-3" />;
  }

  if (cell.role === "static_label") {
    return (
      <span
        className={`whitespace-pre-wrap text-slate-900 ${
          cell.bold ? "font-semibold" : "font-medium"
        }`}
      >
        {cell.label_text}
      </span>
    );
  }

  if (cell.role === "rich_block_slot") {
    const mappedMd = mapped?.richBlocks.get(coord)?.trim();
    if (mappedMd) {
      return (
        <div className="docx-rich-cell text-left text-[12px] text-slate-800 [&_.mote-md]:text-[12px] [&_.mote-md]:text-slate-800">
          <SafeMarkdownPreview
            body={mappedMd}
            vaultPath={vaultPath}
            readOnly
            templatePreview
          />
        </div>
      );
    }
    return (
      <div className="rounded border border-dashed border-sky-300/90 bg-sky-50/55 px-2.5 py-2 text-left text-[11.5px] text-sky-800/85">
        {cell.placeholder || `按实际讨论内容整理「${cell.slot_key || "主要内容"}」`}
      </div>
    );
  }

  if (cell.role === "dynamic_cell") {
    const displayText =
      dynCellText !== undefined && dynCellText.trim().length > 0
        ? dynCellText
        : cell.placeholder || `【填写${cell.slot_key || ""}】`;
    return (
      <div className="space-y-1">
        <RenderInlineSlotValue text={displayText} />
        {showDynamicBadge && (
          <div className="mt-1 flex items-center justify-end gap-1 text-[10px] font-medium text-sky-700/90">
            <Repeat2 className="h-3 w-3 shrink-0" />
            <span>动态行 · 按内容自动增减</span>
          </div>
        )}
      </div>
    );
  }

  // field_slot：优先实时读取唯一事实源 markdownBody 中对应字段
  const hasMapped = mapped !== null && mapped.fieldValues.has(coord);
  const mappedVal = hasMapped ? mapped.fieldValues.get(coord) ?? null : undefined;

  return (
    <div className="space-y-1">
      {cell.preserve_prefix && (
        <div className="text-[12px] font-semibold text-slate-900">
          {cell.preserve_prefix}
        </div>
      )}
      {mappedVal === null ? (
        <span className="inline-block rounded border border-dashed border-amber-300 bg-amber-50/80 px-1.5 py-0.5 text-[10.5px] text-amber-800">
          未在骨架中匹配（导出留空）
        </span>
      ) : (
        <RenderInlineSlotValue
          text={mappedVal || cell.placeholder || `【填写${cell.slot_key || ""}】`}
        />
      )}
    </div>
  );
}
