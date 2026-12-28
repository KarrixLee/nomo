#!/usr/bin/env node
// Forwards to `nomo setup antigravity-install` (engine/src/setup/antigravity.rs), which replaced this script in 2.5.8 (NOM-340).
// Kept because installers from before 2.5.8 run this path after they pull ~/.nomo (see setup-forward.mjs).
// Remove in the release after 3.0.0.
import { forward } from "./setup-forward.mjs";

forward("antigravity-install");
