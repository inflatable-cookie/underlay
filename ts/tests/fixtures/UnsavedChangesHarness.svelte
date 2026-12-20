<script lang="ts">
  import { Switch } from "@inflatable-cookie/poodle-svelte";
  import SpaFormShell from "../../src/patterns/SpaFormShell.svelte";
  import type { SpaNavigateFn, SpaSubmitHandler } from "../../src/patterns/spa-form-types";
  import type { UnsavedChangesDialogCopy } from "../../src/patterns/unsaved-changes.svelte";
  import EntityFormPage from "../../src/templates/EntityFormPage.svelte";
  import EntityRelationField from "../../src/templates/EntityRelationField.svelte";

  let {
    shell = "entity",
    initial = "",
    warnOnUnsavedChanges = true,
    dirty = false,
    navigate,
    onSubmit = async () => ({ success: true }),
    busy = false,
    onBlocked,
    onDiscard,
    unsavedChangesDialog
  }: {
    busy?: boolean;
    onBlocked?: () => void;
    onDiscard?: () => void;
    unsavedChangesDialog?: UnsavedChangesDialogCopy;
    shell?: "entity" | "spa";
    initial?: string;
    warnOnUnsavedChanges?: boolean;
    dirty?: boolean | number;
    navigate?: SpaNavigateFn;
    onSubmit?: SpaSubmitHandler;
  } = $props();

  const Form = $derived(shell === "spa" ? SpaFormShell : EntityFormPage);
  let working = $state(false);
  export function startWork() {
    working = true;
  }

  let relation = $state("");
  let switched = $state(false);
  let richText = $state("");
</script>

<Form
  {warnOnUnsavedChanges}
  {dirty}
  {navigate}
  {onSubmit}
  busy={busy || working}
  {onBlocked}
  {onDiscard}
  {unsavedChangesDialog}
>
  {#snippet children()}
    <label>Name <input name="name" value={initial} /></label>
    <EntityRelationField
      id="owner"
      name="owner"
      label="Owner"
      placeholder="Select owner"
      value={relation}
      items={() => [{ id: "a", label: "First owner" }]}
      toSelectable={(item) => item}
      onChange={(value) => { relation = value; }}
    />
    <input type="hidden" name="switched" value={String(switched)} />
    <Switch ariaLabel="Active" checked={switched} onCheckedChange={(value) => { switched = value; }} />
    <div role="textbox" aria-label="Rich text" tabindex="0" contenteditable="true">
      <p>Initial text</p>
    </div>
    <button type="button" onclick={() => { richText = "<p>Formatted</p>"; }}>Format text</button>
    <input type="hidden" name="body" value={richText} />
    <label>Attachment <input name="attachment" type="file" /></label>
    <button type="submit">Save</button>
  {/snippet}
</Form>
