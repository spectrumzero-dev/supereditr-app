import { expect, it } from "vitest";
import { demo } from "./demo";

it("answers check_protected_tokens with an empty list", () => {
  expect(demo.invoke("check_protected_tokens", { id: 1, text: "Lets ship it." })).toEqual([]);
});
