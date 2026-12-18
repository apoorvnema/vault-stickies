// Just enough of the `obsidian` module for the plugin's encrypt.ts and
// metadataOnRemote.ts to load outside Obsidian.
export class Vault {}
export class TAbstractFile {}
export class TFile {}
export class TFolder {}
export const moment = () => ({ format: () => "" });
export const requestUrl = () => { throw new Error("no network in tests"); };
export const Platform = {};
