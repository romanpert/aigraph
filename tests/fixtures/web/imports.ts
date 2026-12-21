import React, { useState as useS, type FC } from "react";
import * as geo from "@/lib/geo";
import "./styles.css";
import type { Piece } from "@/types/piece";
export { api as client } from "@/lib/api";
export * from "./barrel";
export * as ns from "./ns";
const fs = require("node:fs");
const { join, resolve: res } = require("path");
const Lazy = dynamic(() => import("./Lazy"));

async function load() {
  const mod = await import("./heavy");
  return mod.run();
}

export { load as default, fs };
