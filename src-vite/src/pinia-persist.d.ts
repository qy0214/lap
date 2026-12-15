// The persistence plugin augments pinia's `DefineStoreOptionsBase` with
// `persist`, but the augmentation only applies to a program that imports the
// package. The Vue type-check program starts from the SFCs (main.js is not in
// `include`), so without this import a store's `persist` key is an unknown
// option and pinia's overload silently falls back to a store definition
// without getters or actions. Importing the types here keeps them intact.
import 'pinia-plugin-persistedstate';
