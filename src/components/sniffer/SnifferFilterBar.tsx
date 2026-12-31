import type { SnifferQuery } from "../../types";
import type { SizeUnit } from "./snifferFormat";

interface SnifferFilterBarProps {
  scope: SnifferQuery["scope"];
  search: string;
  filtersOpen: boolean;
  filtered: boolean;
  advancedFilterCount: number;
  kind: string;
  extension: string;
  minSize: string;
  minUnit: SizeUnit;
  maxSize: string;
  maxUnit: SizeUnit;
  modifiedFrom: string;
  modifiedTo: string;
  onScopeChange: (scope: SnifferQuery["scope"]) => void;
  onSearchChange: (value: string) => void;
  onToggleFilters: () => void;
  onClearFilters: () => void;
  onKindChange: (value: string) => void;
  onExtensionChange: (value: string) => void;
  onMinSizeChange: (value: string) => void;
  onMinUnitChange: (unit: SizeUnit) => void;
  onMaxSizeChange: (value: string) => void;
  onMaxUnitChange: (unit: SizeUnit) => void;
  onModifiedFromChange: (value: string) => void;
  onModifiedToChange: (value: string) => void;
}

export function SnifferFilterBar({
  scope,
  search,
  filtersOpen,
  filtered,
  advancedFilterCount,
  kind,
  extension,
  minSize,
  minUnit,
  maxSize,
  maxUnit,
  modifiedFrom,
  modifiedTo,
  onScopeChange,
  onSearchChange,
  onToggleFilters,
  onClearFilters,
  onKindChange,
  onExtensionChange,
  onMinSizeChange,
  onMinUnitChange,
  onMaxSizeChange,
  onMaxUnitChange,
  onModifiedFromChange,
  onModifiedToChange,
}: SnifferFilterBarProps) {
  return (
    <>
      <div className="sniffer-toolbar">
        <select
          aria-label="Result scope"
          value={scope}
          onChange={(event) =>
            onScopeChange(event.target.value as SnifferQuery["scope"])
          }
        >
          <option value="children">Current folder</option>
          <option value="subtreeFiles">Largest files in subtree</option>
        </select>
        <input
          aria-label="Search names and paths"
          type="search"
          placeholder="Search names and paths"
          value={search}
          onChange={(event) => onSearchChange(event.target.value)}
        />
        <button
          type="button"
          aria-expanded={filtersOpen}
          onClick={onToggleFilters}
        >
          Filters
          {advancedFilterCount > 0 ? ` (${advancedFilterCount})` : ""}{" "}
          {filtersOpen ? "▴" : "▾"}
        </button>
        {filtered && (
          <button type="button" onClick={onClearFilters}>
            Clear filters
          </button>
        )}
      </div>

      {filtersOpen && (
        <div className="sniffer-filter-drawer">
          <label className="sniffer-filter-field">
            Item type
            <select
              aria-label="Item kind"
              value={kind}
              onChange={(event) => onKindChange(event.target.value)}
            >
              <option value="all">All items</option>
              <option value="directory">Folders</option>
              <option value="file">Files</option>
              <option value="link">Skipped links</option>
            </select>
          </label>
          <label className="sniffer-filter-field">
            Extension
            <input
              aria-label="Extension"
              placeholder="e.g. mp4, png"
              value={extension}
              onChange={(event) => onExtensionChange(event.target.value)}
            />
          </label>
          <label className="sniffer-filter-field">
            Minimum size
            <div className="sniffer-size-input">
              <input
                aria-label="Minimum size"
                inputMode="numeric"
                placeholder="Any"
                value={minSize}
                onChange={(event) =>
                  onMinSizeChange(event.target.value.replace(/\D/g, ""))
                }
              />
              <select
                aria-label="Minimum size unit"
                value={minUnit}
                onChange={(event) =>
                  onMinUnitChange(event.target.value as SizeUnit)
                }
              >
                <option value="B">B</option>
                <option value="KB">KB</option>
                <option value="MB">MB</option>
                <option value="GB">GB</option>
              </select>
            </div>
          </label>
          <label className="sniffer-filter-field">
            Maximum size
            <div className="sniffer-size-input">
              <input
                aria-label="Maximum size"
                inputMode="numeric"
                placeholder="Any"
                value={maxSize}
                onChange={(event) =>
                  onMaxSizeChange(event.target.value.replace(/\D/g, ""))
                }
              />
              <select
                aria-label="Maximum size unit"
                value={maxUnit}
                onChange={(event) =>
                  onMaxUnitChange(event.target.value as SizeUnit)
                }
              >
                <option value="B">B</option>
                <option value="KB">KB</option>
                <option value="MB">MB</option>
                <option value="GB">GB</option>
              </select>
            </div>
          </label>
          <label className="sniffer-filter-field">
            Modified on or after
            <input
              aria-label="Modified on or after"
              type="date"
              value={modifiedFrom}
              onChange={(event) => onModifiedFromChange(event.target.value)}
            />
          </label>
          <label className="sniffer-filter-field">
            Modified on or before
            <input
              aria-label="Modified on or before"
              type="date"
              value={modifiedTo}
              onChange={(event) => onModifiedToChange(event.target.value)}
            />
          </label>
        </div>
      )}
    </>
  );
}
