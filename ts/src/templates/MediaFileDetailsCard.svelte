<script lang="ts">
  import { Card, Code, DetailItem, DetailSection, DetailSectionGroup, TimeAgo } from "@inflatable-cookie/poodle-svelte";

  interface MediaVersionSummary {
    byteSize?: number | null;
    mimeType?: string | null;
  }

  interface MediaDetailSummary {
    originalFilename?: string | null;
    createdAt: string;
    createdBy?: string | null;
    updatedAt: string;
    updatedBy?: string | null;
    deletedAt?: string | null;
    deletedBy?: string | null;
    currentVersion?: MediaVersionSummary | null;
  }

  interface Props {
    media: MediaDetailSummary;
    formatFileSize: (bytes: number | null) => string;
    originalFilenameLabel?: string;
    fileSizeLabel?: string;
    mimeTypeLabel?: string;
    timestampsTitle?: string;
    fileDetailsTitle?: string;
  }

  let {
    media,
    formatFileSize,
    originalFilenameLabel = "Original filename",
    fileSizeLabel = "File size",
    mimeTypeLabel = "MIME Type",
    timestampsTitle = "Timestamps",
    fileDetailsTitle = "File details"
  }: Props = $props();
</script>

<Card>
  <DetailSectionGroup ariaLabel="Media file details">
    <DetailSection separated={false} ariaLabel={fileDetailsTitle}>
      <DetailItem label={originalFilenameLabel} value={media.originalFilename?.trim() || "—"} />
      {#if media.currentVersion}
        <DetailItem label={fileSizeLabel} value={formatFileSize(media.currentVersion.byteSize ?? null)} />
        <DetailItem label={mimeTypeLabel}>
          <Code source={media.currentVersion.mimeType ?? "—"} inline inlineVariant="plain" typography="inline" size="md" />
        </DetailItem>
      {/if}
    </DetailSection>

    <DetailSection separated={false} ariaLabel={timestampsTitle}>
      <DetailItem label="Created">
        <TimeAgo datetime={media.createdAt} short />
      </DetailItem>
      {#if media.createdBy}
        <DetailItem label="Created by">
          <Code source={media.createdBy} inline inlineVariant="plain" typography="inline" showCopyButton size="md" />
        </DetailItem>
      {/if}
      <DetailItem label="Last updated">
        <TimeAgo datetime={media.updatedAt} short />
      </DetailItem>
      {#if media.updatedBy}
        <DetailItem label="Updated by">
          <Code source={media.updatedBy} inline inlineVariant="plain" typography="inline" showCopyButton size="md" />
        </DetailItem>
      {/if}
      {#if media.deletedAt}
        <DetailItem label="Deleted">
          <span class="underlay-media-file-details-card__deleted-date">
            <TimeAgo datetime={media.deletedAt} short />
          </span>
        </DetailItem>
      {/if}
      {#if media.deletedBy}
        <DetailItem label="Deleted by">
          <Code source={media.deletedBy} inline inlineVariant="plain" typography="inline" showCopyButton size="md" />
        </DetailItem>
      {/if}
    </DetailSection>
  </DetailSectionGroup>
</Card>

<style>
  .underlay-media-file-details-card__deleted-date {
    color: var(--underlay-color-danger, var(--poodle-color-status-danger));
  }
</style>
