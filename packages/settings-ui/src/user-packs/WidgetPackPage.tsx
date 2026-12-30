import {
  Button,
  Dialog,
  DialogTrigger,
  Card,
  CardContent,
  Table,
  TableHead,
  TableHeader,
  TableRow,
  TableBody,
  TableCell,
  AlertDialogTrigger,
  AlertDialog,
  toaster,
} from '@glzr/components';
import { useLocation, useNavigate, useParams } from '@solidjs/router';
import { IconPlus, IconTrash } from '@tabler/icons-solidjs';
import { createMemo, Show } from 'solid-js';

import { AppBreadcrumbs, CreateWidgetArgs, useUserPacks } from '~/common';
import {
  packFieldsToSave,
  reportingFailure,
  saveAndFollowRename,
} from '~/common/desktop/pack-list';
import { CreateWidgetDialog, DeleteWidgetDialog } from './dialogs';
import { WidgetPackForm } from './WidgetPackForm';

export function WidgetPackPage() {
  const params = useParams();
  const navigate = useNavigate();
  const location = useLocation();
  const userPacks = useUserPacks();

  const selectedPack = createMemo(() =>
    userPacks.allPacks()?.find(pack => pack.id === params.packId),
  );

  const otherPackIds = createMemo(() =>
    (userPacks.allPacks() ?? [])
      .map(pack => pack.id)
      .filter(id => id !== params.packId),
  );

  const isMarketplacePack = createMemo(
    () => selectedPack()?.type === 'marketplace',
  );

  /** Shows a failure of the app to save under `title`. */
  function showFailure(title: string) {
    return (err: unknown) =>
      toaster.show({
        title,
        description: String(err),
        variant: 'destructive',
      });
  }

  async function onCreateWidget(args: CreateWidgetArgs) {
    await reportingFailure(
      () => userPacks.createWidget(args),
      showFailure('The widget was not created.'),
    );
  }

  return (
    <div class="container mx-auto pt-3.5 pb-32">
      <Show when={selectedPack()}>
        <AppBreadcrumbs
          entries={[
            {
              href: `/packs/${selectedPack().id}`,
              content: selectedPack().id,
            },
          ]}
        />

        <h1 class="text-3xl font-bold mb-4">Widget Pack</h1>

        <WidgetPackForm
          pack={selectedPack()}
          takenNames={otherPackIds()}
          onChange={form => {
            if (form.isDirty() && !form.hasError()) {
              const shownPackId = selectedPack().id;
              const args = packFieldsToSave(form.value);

              saveAndFollowRename({
                shownPackId,
                save: () => userPacks.updatePack(shownPackId, args),
                reportFailure: showFailure('The pack was not saved.'),
                currentPath: () => location.pathname,
                navigate,
              });
            }
          }}
          disabled={isMarketplacePack()}
        />

        <Card>
          <CardContent class="pt-6">
            <div class="flex justify-between items-center mb-4">
              <h2 class="text-xl font-semibold">Widgets</h2>

              <Dialog>
                <DialogTrigger>
                  <Button variant="outline" disabled={isMarketplacePack()}>
                    <IconPlus class="mr-2 h-4 w-4" />
                    Add widget
                  </Button>
                </DialogTrigger>
                <CreateWidgetDialog
                  packId={selectedPack().id}
                  onSubmit={onCreateWidget}
                />
              </Dialog>
            </div>

            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Name</TableHead>
                  <TableHead>HTML Path</TableHead>
                  <TableHead class="w-[100px]">Actions</TableHead>
                </TableRow>
              </TableHeader>

              <TableBody>
                {selectedPack()?.widgets.map(config => (
                  <TableRow
                    class="cursor-pointer"
                    onClick={() =>
                      navigate(
                        `/packs/${selectedPack().id}/${config.name}`,
                      )
                    }
                  >
                    <TableCell>{config.name}</TableCell>
                    <TableCell>{config.htmlPath}</TableCell>
                    <TableCell onClick={e => e.stopPropagation()}>
                      <AlertDialog>
                        <AlertDialogTrigger disabled={isMarketplacePack()}>
                          <Button
                            variant="outline"
                            size="icon"
                            class="text-red-500 hover:text-red-600"
                            disabled={isMarketplacePack()}
                          >
                            <IconTrash class="h-4 w-4" />
                          </Button>
                        </AlertDialogTrigger>
                        <DeleteWidgetDialog
                          widget={config}
                          onDelete={() => {
                            const packId = selectedPack().id;

                            reportingFailure(
                              () =>
                                userPacks.deleteWidget(
                                  packId,
                                  config.name,
                                ),
                              showFailure('The widget was not deleted.'),
                            );
                          }}
                        />
                      </AlertDialog>
                    </TableCell>
                  </TableRow>
                ))}

                {selectedPack()?.widgets.length === 0 && (
                  <TableRow>
                    <TableCell
                      colSpan={3}
                      class="text-center text-muted-foreground"
                    >
                      No widgets added yet
                    </TableCell>
                  </TableRow>
                )}
              </TableBody>
            </Table>
          </CardContent>
        </Card>
      </Show>
    </div>
  );
}
