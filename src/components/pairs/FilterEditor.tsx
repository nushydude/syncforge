import { useId, useState } from "react";
import {
  addFilterPattern,
  filtersToText,
  parseFilterLines,
  pathMatchesFilters,
  removeFilterPattern,
} from "../../lib/filterPatterns";
import type { Filters } from "../../types";

const COMMON_EXCLUDE_PRESETS: ReadonlyArray<{
  pattern: string;
  label: string;
}> = [
  { pattern: ".git/**", label: ".git" },
  { pattern: "node_modules/**", label: "node_modules" },
  { pattern: "*.tmp", label: "*.tmp" },
  { pattern: "Thumbs.db", label: "Thumbs.db" },
  { pattern: ".DS_Store", label: ".DS_Store" },
  { pattern: "*.log", label: "*.log" },
  { pattern: "dist/**", label: "dist" },
];

interface FilterEditorProps {
  filters: Filters;
  onChange: (filters: Filters) => void;
  disabled?: boolean;
}

function PatternList({
  title,
  patterns,
  onRemove,
  disabled,
}: {
  title: string;
  patterns: string[];
  onRemove: (index: number) => void;
  disabled?: boolean;
}) {
  return (
    <div className="filter-list">
      <h4>{title}</h4>
      {patterns.length === 0 ? (
        <p className="filter-empty">No patterns</p>
      ) : (
        <ul>
          {patterns.map((pattern, index) => (
            <li key={`${pattern}-${index}`}>
              <code>{pattern}</code>
              <button
                type="button"
                className="btn-icon"
                onClick={() => onRemove(index)}
                disabled={disabled}
                aria-label={`Remove ${pattern}`}
              >
                ×
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function FilterEditor({
  filters,
  onChange,
  disabled,
}: FilterEditorProps) {
  const [includeDraft, setIncludeDraft] = useState("");
  const [excludeDraft, setExcludeDraft] = useState("");
  const [testPath, setTestPath] = useState("notes.txt");
  const testPathId = useId();

  const applyInclude = () => {
    const lines = parseFilterLines(includeDraft);
    if (lines.length === 0) {
      return;
    }
    let include = [...filters.include];
    for (const line of lines) {
      include = addFilterPattern(include, line);
    }
    onChange({ ...filters, include });
    setIncludeDraft("");
  };

  const applyExclude = () => {
    const lines = parseFilterLines(excludeDraft);
    if (lines.length === 0) {
      return;
    }
    let exclude = [...filters.exclude];
    for (const line of lines) {
      exclude = addFilterPattern(exclude, line);
    }
    onChange({ ...filters, exclude });
    setExcludeDraft("");
  };

  const togglePreset = (pattern: string) => {
    const existingIndex = filters.exclude.indexOf(pattern);
    const exclude =
      existingIndex >= 0
        ? removeFilterPattern(filters.exclude, existingIndex)
        : addFilterPattern(filters.exclude, pattern);
    onChange({ ...filters, exclude });
  };

  const trimmedTestPath = testPath.trim();
  const testMatched =
    trimmedTestPath.length > 0 && pathMatchesFilters(trimmedTestPath, filters);

  return (
    <fieldset className="filter-editor" disabled={disabled}>
      <legend>Include / exclude filters</legend>
      <p className="field-hint">
        Glob patterns (e.g. <code>*.txt</code>, <code>folder/**</code>). One per
        line when adding.
      </p>

      <div className="filter-presets">
        <span className="filter-presets-label">Common excludes:</span>
        <div className="filter-preset-chips">
          {COMMON_EXCLUDE_PRESETS.map(({ pattern, label }) => {
            const active = filters.exclude.includes(pattern);
            return (
              <button
                key={pattern}
                type="button"
                className={active ? "btn-sm btn-secondary" : "btn-sm"}
                aria-pressed={active}
                disabled={disabled}
                onClick={() => togglePreset(pattern)}
                title={
                  active
                    ? `Remove exclude pattern ${pattern}`
                    : `Exclude ${pattern}`
                }
              >
                {active ? `✓ ${label}` : `+ ${label}`}
              </button>
            );
          })}
        </div>
      </div>

      <div className="filter-add">
        <label>
          Add include patterns
          <textarea
            value={includeDraft}
            onChange={(e) => setIncludeDraft(e.target.value)}
            placeholder={filtersToText(["*.doc", "*.pdf"])}
            rows={2}
          />
        </label>
        <button type="button" onClick={applyInclude} disabled={disabled}>
          Add include
        </button>
      </div>

      <div className="filter-add">
        <label>
          Add exclude patterns
          <textarea
            value={excludeDraft}
            onChange={(e) => setExcludeDraft(e.target.value)}
            placeholder={filtersToText(["*.tmp", "Thumbs.db"])}
            rows={2}
          />
        </label>
        <button type="button" onClick={applyExclude} disabled={disabled}>
          Add exclude
        </button>
      </div>

      <div className="filter-columns">
        <PatternList
          title="Include"
          patterns={filters.include}
          onRemove={(index) =>
            onChange({
              ...filters,
              include: removeFilterPattern(filters.include, index),
            })
          }
          disabled={disabled}
        />
        <PatternList
          title="Exclude"
          patterns={filters.exclude}
          onRemove={(index) =>
            onChange({
              ...filters,
              exclude: removeFilterPattern(filters.exclude, index),
            })
          }
          disabled={disabled}
        />
      </div>

      <div className="filter-tester">
        <label htmlFor={testPathId}>Test a relative path</label>
        <div className="filter-tester-row">
          <input
            id={testPathId}
            type="text"
            value={testPath}
            onChange={(e) => setTestPath(e.target.value)}
            placeholder="e.g. docs/notes.txt or node_modules/pkg/index.js"
            disabled={disabled}
          />
          {trimmedTestPath.length > 0 && (
            <span
              className={
                testMatched ? "sf-pill sf-pill-success" : "sf-pill sf-pill-warn"
              }
              role="status"
            >
              {testMatched ? "Included" : "Excluded"}
            </span>
          )}
        </div>
      </div>
    </fieldset>
  );
}
