import type { SnifferMapTile } from "../../types";

export interface SnifferTileView {
  tile: SnifferMapTile;
  weight: number;
  formattedSize: string;
}

interface SnifferStorageMapProps {
  filtered: boolean;
  maxVisualTiles: number;
  mapTotalFormatted: string;
  mapHidden: boolean;
  otherOpen: boolean;
  hasOtherTile: boolean;
  tileViews: SnifferTileView[];
  onToggleHidden: () => void;
  onClickOther: () => void;
  onCloseOther: () => void;
  onSelectTileNode: (nodeId: string) => void;
}

export function SnifferStorageMap({
  filtered,
  maxVisualTiles,
  mapTotalFormatted,
  mapHidden,
  otherOpen,
  hasOtherTile,
  tileViews,
  onToggleHidden,
  onClickOther,
  onCloseOther,
  onSelectTileNode,
}: SnifferStorageMapProps) {
  return (
    <>
      <header className="sniffer-map-header">
        <div>
          <h3>{filtered ? "Filtered results" : "Storage map"}</h3>
          <p>
            Top {maxVisualTiles} largest items proportional to logical size
            (remaining grouped in Other). Displayed: {mapTotalFormatted}.
          </p>
        </div>
        <button type="button" onClick={onToggleHidden}>
          {mapHidden ? "Show map" : "Hide map"}
        </button>
      </header>
      {!mapHidden && (
        <div className="sniffer-map sniffer-map-indexed">
          {tileViews.map(({ tile, weight, formattedSize }) => (
            <button
              type="button"
              key={`${tile.kind}-${tile.nodeId ?? "other"}`}
              className={`sniffer-tile ${tile.kind === "other" ? "other" : "folder"}`}
              style={{ flex: `${weight} 1 0%` }}
              title={`${tile.name} — ${formattedSize}`}
              onClick={() => {
                if (!tile.nodeId) {
                  onClickOther();
                  return;
                }
                onSelectTileNode(tile.nodeId);
              }}
            >
              <span className="sniffer-tile-name">{tile.name}</span>
              <span className="sniffer-tile-size">{formattedSize}</span>
            </button>
          ))}
        </div>
      )}
      {otherOpen && hasOtherTile && (
        <section className="sniffer-other" aria-label="Other indexed items">
          <div>
            <strong>Other items</strong>
            <span>
              Browse the paged table below for items outside the top 40.
            </span>
          </div>
          <button type="button" onClick={onCloseOther}>
            Close
          </button>
        </section>
      )}
    </>
  );
}
