// replay LIST N: asks the disk exactly what LIST says (lstat+open each D, fstatat each F under it), one thread. Prints median and best.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
static int c(const void*a,const void*b){double x=*(double*)a,y=*(double*)b;return x<y?-1:x>y;}
int main(int n,char**v){FILE*f=fopen(v[1],"r");static char*l[2000000];long k=0;char*p=0;size_t z=0;ssize_t r;
while((r=getline(&p,&z,f))>0){p[r-1]=0;l[k++]=strdup(p);}
int N=atoi(v[2]);double t[N];long D=0,F=0,miss=0;
for(int i=0;i<N;i++){struct timespec a,b;struct stat s;int d=-1;D=F=miss=0;clock_gettime(CLOCK_MONOTONIC,&a);
for(long j=0;j<k;j++)if(*l[j]=='D'){if(d>=0)close(d);miss+=lstat(l[j]+1,&s)<0;d=(j+1<k&&*l[j+1]=='F')?open(l[j]+1,O_RDONLY|O_DIRECTORY|O_NOFOLLOW|O_NOATIME):-1;D++;}
else{F++;miss+=fstatat(d,l[j]+1,&s,AT_SYMLINK_NOFOLLOW)<0;}
if(d>=0)close(d);clock_gettime(CLOCK_MONOTONIC,&b);t[i]=(b.tv_sec-a.tv_sec)*1e3+(b.tv_nsec-a.tv_nsec)/1e6;}
printf("folders %ld big files %ld missing %ld  first %.1f",D,F,miss,t[0]);qsort(t,N,sizeof*t,c);printf("  median %.1f  best %.1f ms\n",t[N/2],t[0]);}
