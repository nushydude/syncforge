import { fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { describe, expect, it } from "vitest";
import { FilterEditor } from "../components/pairs/FilterEditor";
import type { Filters } from "../types";

function Harness({ initial }: { initial?: Filters }) {
  const [filters, setFilters] = useState<Filters>(
    initial ?? { include: [], exclude: [] },
  );
  return <FilterEditor filters={filters} onChange={setFilters} />;
}

describe("FilterEditor", () => {
  it("toggles common exclude presets and updates live path matching", () => {
    render(<Harness />);

    const testInput = screen.getByLabelText("Test a relative path");
    fireEvent.change(testInput, {
      target: { value: "node_modules/pkg/index.js" },
    });
    expect(screen.getByRole("status")).toHaveTextContent("Included");

    const nodeModulesPreset = screen.getByRole("button", {
      name: /\+ node_modules/i,
    });
    fireEvent.click(nodeModulesPreset);

    expect(
      screen.getByRole("button", { name: /✓ node_modules/i }),
    ).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("status")).toHaveTextContent("Excluded");

    fireEvent.click(screen.getByRole("button", { name: /✓ node_modules/i }));
    expect(screen.getByRole("status")).toHaveTextContent("Included");
  });
});
